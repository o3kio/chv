# Installer Reference

This page documents both CHV host installers:

- `scripts/install.sh` — the qualified production path. It installs the
  release tarball, enables `[webui]` so the control plane serves the UI/API on
  loopback `:8080`, and installs a **proxy-only** nginx TLS edge on `:443`
  (with `:80` redirecting to HTTPS), generates a TLS CA, service certificates,
  and a CHV-CA-signed edge certificate (or validates and copies
  `INSTALL_CHV_TLS_CERT`/`INSTALL_CHV_TLS_KEY`), pins `CHV_COOKIE_SECURE=1`
  in `/etc/chv/webui.env`, proxies `/ws/vms/{node_id}/{vm_id}/console`
  **unchanged** to the BFF on `127.0.0.1:8080` (preserving WebSocket headers
  and long timeouts, while rejecting `/internal/` with 404) over `wss://`, and
  seeds the admin login, default network, and `dev-vm-1`. Remote serial
  console and boot-log ride the existing control-plane → agent mTLS gRPC
  transport (`[agent.grpc]`, default `:9443`) on multi-host and the existing
  Unix socket on single-host, bridged by the BFF behind the TLS edge — there
  is **no new node port**. `console_bind = "127.0.0.1:8444"` remains the
  loopback default for all-in-one and node roles; direct `:8444` access is
  legacy/opt-in and must not be exposed to untrusted networks. Only the
  existing management mTLS `:9443` may be reachable from the control plane to
  nodes, restricted to the control-plane/management network; never open
  `8444` remotely for this feature. The installer also seeds the legacy
  create-once drop-in `/etc/nginx/conf.d/chv-console-backends.conf` only when
  absent (default `127.0.0.1:8444`, inert on a control-plane-only host); it is
  **legacy/deprecated**, not referenced by the managed site, and preserved so
  installer reruns preserve operator mappings. The managed relay is gated on
  manually provisioned hardened console-ticket signing keys and the owning
  node advertising `console.rpc-v1` — the installer does **not** generate or
  configure those keys. Operators must provision a CP-only Ed25519 private key
  (`[secrets] console_ticket_signing_key_path`) and copy its public
  verification key to each agent (`[secrets] console_ticket_verify_key_path`);
  until then console/boot-log fail closed with typed
  `CONSOLE_ROUTE_UNAVAILABLE`. See
  [OPERATIONS.md Console and boot-log ticket signing keys](../OPERATIONS.md#console-and-boot-log-ticket-signing-keys-1348)
  and [DEPLOYMENT.md](../DEPLOYMENT.md#provisioning-consoleboot-log-ticket-signing-keys-manual).
  Multi-host console/boot-log through the managed bridge is
  `[CODE-SUPPORTED, UNQUALIFIED]` until live qualification evidence exists.
  Legacy direct mode requires explicit default-off
  `console_legacy_direct_enabled = true` opt-in. It does not install `chvctl`.
  Basic WebUI/API access does not require nginx (the binary also supports
  `[http_tls]`); browser and `chvctl` serial console and boot-log access
  require the installed proxy-only nginx TLS edge (#1345), and the edge alone
  does not enable or qualify the managed relay, which remains default-off and
  unqualified.
- `scripts/quick-install.sh` — the lab path, currently
  `[CONTAINER-VERIFIED]`. It prefers `.deb`/`.rpm` packages (or the tarball),
  has the control-plane binary serve the UI directly over HTTPS on
  `0.0.0.0:443` via `[http_tls]` (D7 default, HSTS, Secure cookies via
  `/etc/chv/webui.env`), and installs no nginx. Direct `[http_tls]` supports
  **basic WebUI/API only**; the same-origin `/ws/vms/...` route exists on that
  listener, but browser and `chvctl` serial console and boot-log access require
  the installed proxy-only nginx TLS edge (#1345). The managed relay remains
  default-off/unqualified, is not enabled or qualified by the edge, and stays
  gated on manually provisioned hardened console-ticket signing keys (not
  generated or configured by this installer: set
  `[secrets] console_ticket_signing_key_path` on the control plane and
  `console_ticket_verify_key_path` on the agent) and the owning node
  advertising `console.rpc-v1`; legacy `agent_ws_address` direct mode requires
  explicit default-off `console_legacy_direct_enabled = true` opt-in and is
  discouraged. `console_bind = "127.0.0.1:8444"` stays loopback-only and must
  never be exposed. A fresh
  install can explicitly opt out to plain HTTP on `0.0.0.0:8080` with
  `INSTALL_CHV_PLAINTEXT_HTTP=1`; existing configs are preserved on rerun. It
  seeds the admin login and a bootstrap token but no network, VM, or base
  image, and it installs `chvctl`.

The scripts are the source of truth. This page describes them as of
2026-12-16; if the page and a script disagree, the script wins. For the
step-by-step path, see the [Quickstart](quickstart.md).

> **Warning:** `scripts/install.sh` has no `--help` or usage function, and it
> silently ignores unknown arguments. Running `install.sh --help` will proceed
> with an installation. Do not use `--help` to inspect it; read this page or
> the script header instead.

## `install.sh` environment variables

`install.sh` requires root and bash. It is normally run as
`curl … | sudo bash -s` (not `sh`), or from a checkout as
`sudo ./scripts/install.sh`.

| Variable | Default | Effect | Consequence / warning |
|---|---|---|---|
| `INSTALL_CHV_VERSION` | `latest` | Tag to install, without the leading `v`. `latest` resolves `releases/latest` through the GitHub API. | `install.sh` does **not** strip a leading `v`; `v0.4.0-rc.23` builds a `vv0.4.0-rc.23` URL and fails. If the API request fails or `curl` is unavailable, the script falls back to a hardcoded `0.3.0` offline pin and warns that it is not the resolved latest release. A 404 (no stable release) is fatal instead of falling back. |
| `INSTALL_CHV_TARBALL_PATH` | unset | Use a local release file or directory instead of downloading from GitHub. | A file is verified only by `INSTALL_CHV_TARBALL_SHA256`. A directory is used as-is with **no authenticity or integrity check**. Local modes do not fetch published signatures even when a GPG key is configured. Keep the `chv-<version>-linux-amd64` filename or set `INSTALL_CHV_VERSION`; an unrecognized name with no explicit version is labeled with the `0.3.0` offline fallback. |
| `INSTALL_CHV_TARBALL_SHA256` | unset | Expected 64-hex SHA-256 of the local tarball. | If unset, a local tarball is installed with **no integrity check**. The value must be exactly 64 hexadecimal characters. |
| `CHV_RELEASE_GPG_PUBKEY` | unset | ASCII-armored release signing public key. | When set (or when `INSTALL_CHV_GPG_PUBKEY_FILE` is set), signatures are **required**: missing or invalid signatures are fatal. Mutually exclusive with `INSTALL_CHV_GPG_PUBKEY_FILE`. |
| `INSTALL_CHV_GPG_PUBKEY_FILE` | unset | Path to the ASCII-armored release signing public key. | Same fail-closed behavior as `CHV_RELEASE_GPG_PUBKEY`; setting both is fatal. The file must be readable and the key usable (not expired or revoked). |
| `INSTALL_CHV_BASE_IMAGE_SHA256` | unset | Expected SHA-256 of the downloaded Ubuntu noble base image. | Unset means the mutable `noble/current` image is fetched over TLS only; the installer warns about that trust gap. Pin a digest for production. |
| `INSTALL_CHV_SKIP_DEPS` | `0` | Set to `1` to skip apt dependency installation. | The operator must supply every dependency; a missing dependency surfaces later as a service failure. |
| `INSTALL_CHV_SKIP_CLOUD_HV` | `0` | Set to `1` to skip the pinned Cloud Hypervisor and `ch-remote` install entirely. | No version gate runs on this path. The host must already provide compatible binaries; otherwise VMs fail later at runtime. |
| `INSTALL_CHV_ALLOW_VMM_MISMATCH` | `0` | Set to `1` to keep host Cloud Hypervisor / `ch-remote` binaries whose major.minor differs from the qualified pin (v53.0). | The resulting install is **OFF-PIN and UNQUALIFIED**. The installer replaces mismatched binaries with pinned, digest-verified static binaries by default. |
| `INSTALL_CHV_FIRMWARE_OVERRIDE` | unset | Explicit path to a local firmware image to install instead of the pinned edk2 download. | Must name the regular firmware file itself (no symlinks). Once set, a missing, non-regular, symlinked, or unreadable path is fatal instead of falling back to the pin. The image is hashed and recorded in root-owned `/etc/chv/firmware-provenance.json`, but custom firmware is **UNQUALIFIED**; it is not proof that the image is bootable or supported. A bare `/root/CLOUDHV.fd` is ignored unless this is set. |
| `INSTALL_CHV_BRIDGE_IFACE` | `ens19` | Host interface used by the legacy bridge/NAT bootstrap. | Only used on the legacy `INSTALL_CHV_NO_SEED=1` path; the default seeded network is owned by `chv-nwd` and NAT is subnet-wide, so this variable does not select the seeded path's uplink. |
| `INSTALL_CHV_BRIDGE_NAME` | `chvbr0` | Name of the legacy bridge. On the seeded path it is the bridge the installer cleans up. | Dev convenience only; qualified networks are created through the API and managed by `chv-nwd` as `br-<id>` (or `br-<first8><hash>` past 15 characters). |
| `INSTALL_CHV_BRIDGE_CIDR` | `10.200.0.1/24` | Gateway CIDR for the seeded default network; the same value configures the legacy bridge/NAT path when seeding is disabled. | Must not collide with an existing network or gateway owner. The seeded network uses the derived subnet (for the default, `10.200.0.0/24`). |
| `INSTALL_CHV_NO_SEED` | `0` | Set to `1` to skip default network and test-VM creation. | The install ends without the seeded `dev-vm-1` and default network. The legacy bridge path is used instead of the seeded API path. |
| `INSTALL_CHV_NO_BRIDGE` | `0` | Set to `1` to skip the installer's bridge/NAT bootstrap, including the forwarding and `MASQUERADE` rules it would add. | The seeded default network still exists, but guests have no external connectivity unless you provide forwarding and NAT out of band; the installer warns about this. |
| `INSTALL_CHV_PLAINTEXT_HTTP` | `0` | Set to `1` to opt out of the D7 default TLS edge and serve plain HTTP `:80` (logs a warning and removes `/etc/chv/webui.env`). | Explicit opt-out only; loses HSTS and Secure-cookie guarantees. A later run without the opt-out returns to TLS; persistent data blocks an in-place `install.sh` re-run (`--wipe` for a rebuild). |
| `INSTALL_CHV_TLS_CERT` / `INSTALL_CHV_TLS_KEY` | generated CHV-CA-signed pair | Paths to an operator-supplied edge certificate/key pair. | Both must be set together and name readable regular files with parseable, matching, unexpired PEM; the key must not be world-readable. Validated and copied to `/etc/chv/certs/edge.{crt,key}` (cert `0644 root:root`, key `0600 root:root`); material is never logged. |
| `INSTALL_CHV_WIPE` | `0` | Set to `1` to wipe the previous deployment first, including VMs and the control-plane database. | Destructive. See the wipe table below. Equivalent to `--wipe` / `--fresh`. |
| `GITHUB_REPO` | `o3kio/chv` | GitHub repository used for release and API URLs. | A fork or mirror must publish the same release asset names and API shape. |
| `CHV_HOST_ETC` | `/etc` | Host configuration root for files CHV creates. | Primarily a sandbox/test override; changing it on a real host diverges from the documented paths and systemd units. |
| `CHV_NGINX_DIR` | `/etc/nginx` | nginx configuration root for the generated site and `conf.d` drop-ins. | Primarily a sandbox/test override; changing it on a real host diverges from the documented paths and systemd units. |
| `CHV_IPTABLES_RULES_V4` | unset | Persisted iptables rules file used when cleaning CHV NAT state. | Defaults to `${CHV_HOST_ETC}/iptables/rules.v4`; primarily a sandbox/test override. |

## `install.sh` flags and `--wipe`

The wipe flags `--wipe` and `--fresh` are identical. Role flags (`--role`,
`--control-plane-url`, `--control-plane-address`, `--control-plane-dns`,
`--node-id`, `--advertise-addr`, `--grpc-bind`, `--agent-bind`,
`--bootstrap-token`, `--bootstrap-token-file`, `--bootstrap-cert`,
`--bootstrap-key`, `--control-plane-ca-cert`, `--client-ca-cert`,
`--jwt-secret-file`, `--rotate-jwt-secret`, and `--confirm-clean-pki`) are
listed in the role section below. Unknown arguments are a usage error.

| Flag | Effect |
|---|---|
| `--wipe` | Full teardown before installing. |
| `--fresh` | Alias for `--wipe`. |

A plain re-run **refuses** when persistent data is present (`/var/lib/chv/agent/vms`, agent images, `storage/localdisk`, user images, or the control-plane database). It does not silently destroy VMs or the database.

| `--wipe` destroys | `--wipe` preserves |
|---|---|
| CHV services and systemd units; running CHV VMMs; agent VM runtime state (`agent/vms`, `agent/*.img`) | The `chv` and `chv-stord` users and groups |
| Host network state, bridges, namespaces, taps, NAT/nftables state | `/var/lib/chv/images` (including imported images) |
| Core authority state (node identity, `core.db`, runtime-authority lease, node-cache archive) | `/var/lib/chv/hypervisor-fw` |
| `/etc/chv` (config, certs, secrets, bootstrap token, admin password file, firmware provenance) | — |
| `/var/lib/chv/cache`, `/var/lib/chv/storage`, and `/var/lib/chv/monitoring` | Installed apt packages and nginx itself |
| Legacy agent certificates and the control-plane database (including WAL/SHM) | `/var/lib/chv/backups` (pre-migration DB snapshots) |
| `/run/chv`, `/var/log/chv`, `/opt/chv/ui`, `/usr/local/share/chv/migrations`, `/usr/local/share/chv/monitoring-migrations`, CHV binaries | `/usr/local/bin/cloud-hypervisor` and `ch-remote` |
| The nginx CHV site, `/etc/nginx/conf.d/chv-websocket-map.conf`, `/etc/nginx/conf.d/chv-console-backends.conf`, `/etc/chv/webui.env`, and the CHV tmpfiles entry | — |

### Multi-host role installs

`--role=control-plane` and `--role=node` are described in
[DEPLOYMENT.md §3](../DEPLOYMENT.md#3-node). Installer-specific behavior that
differs from the all-in-one path:

- Node file inputs (`--bootstrap-cert`, `--bootstrap-key`,
  `--control-plane-ca-cert`, `--client-ca-cert`, `--bootstrap-token-file`,
  and their inline/env equivalents) are staged into a root-only `0700`
  directory under `/run` and validated **before** `--wipe` runs. The JWT
  source (`--jwt-secret-file`, `CHV_JWT_SECRET`, or the existing
  `${CHV_CONFIG_DIR}/jwt.secret`) is read into memory and length-checked in
  the same pre-wipe pass. A missing, unreadable, empty, malformed, or
  mismatched input aborts before any service stop or state removal.
- That pre-wipe validation requires `openssl` to be installed already. It runs
  before `install_dependencies`, so a minimal node host must provide
  `openssl` before invoking the installer (`INSTALL_CHV_SKIP_DEPS=1` does not
  change this).
- `--role=control-plane` validates `CHV_JWT_SECRET` presence/length and the
  `--rotate-jwt-secret` candidate requirement before `--wipe`. PKI generation
  remains after the wipe because it writes into the config root the wipe
  removes.
- A `--role=node --wipe` run without `--jwt-secret-file` or `CHV_JWT_SECRET`
  reuses `${CHV_CONFIG_DIR}/jwt.secret` from the deployment being destroyed and
  prints a warning. Pass the current control plane's secret explicitly when
  rebuilding.
- `--role=control-plane` provisions the pinned firmware at
  `/var/lib/chv/hypervisor-fw` (honouring `INSTALL_CHV_FIRMWARE_OVERRIDE` and
  writing `/etc/chv/firmware-provenance.json`) before starting the control
  plane, because `chv-controlplane` registers its content identity for v1
  firmware boot admission. A clean control-plane-only install without it fails
  firmware VM creates closed with `BOOT_ARTIFACT_UNAVAILABLE`.
- `--role=control-plane` installs the nginx edge and proxies
  `/ws/vms/{node_id}/{vm_id}/console` unchanged to the BFF on
  `127.0.0.1:8080`; no per-node `$ws_backend` `IP:8444` entries are required
  on the managed path. Remote serial console and boot-log ride the existing
  control-plane → agent mTLS gRPC `[agent.grpc]` (default `:9443`) on
  multi-host and the existing Unix socket on single-host, bridged by the BFF
  behind the TLS edge — **no new node port**. `console_bind =
  "127.0.0.1:8444"` remains loopback-default on all-in-one and node roles;
  direct `:8444` access is legacy/opt-in and must not be exposed to untrusted
  networks. Only the existing management mTLS `:9443` may be reachable from
  the control plane to nodes, restricted to the control-plane/management
  network; never open `8444` remotely for this feature. Multi-host
  console/boot-log through the managed bridge is `[CODE-SUPPORTED, UNQUALIFIED]`
  until live qualification evidence exists; old agents fail closed with typed
  `CONSOLE_ROUTE_UNAVAILABLE` and never fall back to `:8444`.

  For legacy direct compatibility the installer still seeds the create-once
  drop-in `/etc/nginx/conf.d/chv-console-backends.conf` only when absent
  (default `127.0.0.1:8444`, inert on a control-plane-only host); it is
  **legacy/deprecated**, not referenced by the managed site, and installer
  reruns preserve operator mappings. Remove it once no legacy mapping depends
  on it. `agent_ws_address`, `?proxied=false`, and this direct-to-agent map
  are legacy/direct mode, preserved only for explicit compatibility behind the
  default-off `console_legacy_direct_enabled = true` opt-in, and not required
  or configured by default. If you maintain legacy entries, add one `node_id` ->
  console backend entry per node using an `IP:port` literal (no nginx resolver
  is configured, so hostname values fail with 502 `no resolver defined`); map
  keys are PCRE regexes over raw `$request_uri`. Installer-accepted and
  `scripts/gen-node-bootstrap-cert.sh`-minted node ids use `[A-Za-z0-9._-]`,
  so escape `.` as `\.`; the control-plane `NodeId`/enrollment path does not
  enforce that character set, so for an existing or hand-minted node id
  containing other PCRE metacharacters escape every PCRE metacharacter and
  validate with `nginx -t`. Use canonical unencoded node ids (percent-encoded
  variants fall through to `default`). ADR-029 (#1348). See
  [DEPLOYMENT.md § Multi-Node WebSocket Console Routing](../DEPLOYMENT.md#multi-node-websocket-console-routing).

## `quick-install.sh` flags

`quick-install.sh` requires root and `systemctl` (except with `--dry-run`) and
requires `curl`. It accepts both file execution and the curl-pipe form
(`… | sudo bash -s -- <flags>`).

| Flag | Effect |
|---|---|
| `--version <v>` (also `--version=<v>`) | Install a specific tagged release. A leading `v` is stripped; RC versions are accepted; `nightly` is rejected. |
| `--tarball` | Force the tarball artifact leg instead of `.deb`/`.rpm` detection. This is not a local path option. |
| `--dry-run` | Resolve the release, download and verify checksums, and change nothing. No root or `systemctl` required. Cannot be combined with `--uninstall`. |
| `--force` | Bypass existing-install guards (including an existing `install.sh` layout). It does **not** bypass the version floor, architecture check, or checksum verification. |
| `--uninstall` | Stop and remove CHV software, including installed unit, UI, migration, and edge files; preserve `/etc/chv` and `/var/lib/chv`. |
| `--purge` | With `--uninstall`, also remove data and configuration. Service users are retained. Without `--uninstall`, it has no effect. |
| `-h`, `--help` | Print usage and exit. |

`--wipe` and `--fresh` are fatal here: use `--uninstall --purge`, then re-run.
An unknown argument is fatal.

## `quick-install.sh` environment variables

| Variable | Default | Effect | Consequence / warning |
|---|---|---|---|
| `INSTALL_CHV_VERSION` | `latest` | Version to install, without the leading `v`. | `latest` currently resolves `0.3.0`, which fails the script's `0.4.0` floor. Pin `0.4.0-rc.23` until `0.4.0` is stable. |
| `GITHUB_REPO` | `o3kio/chv` | GitHub repository used for release and API URLs. | Must publish the expected asset names. |
| `INSTALL_CHV_SKIP_DEPS` | `0` | Set to `1` to skip dependency installation. | The operator must supply the package/runtime dependencies. |
| `INSTALL_CHV_SKIP_CLOUD_HV` | `0` | Set to `1` to skip the pinned Cloud Hypervisor and `ch-remote` install entirely. | No version gate runs on this path. The host must already provide compatible binaries; otherwise VMs fail later at runtime. |
| `INSTALL_CHV_ALLOW_VMM_MISMATCH` | `0` | Set to `1` to keep off-pin host VMM binaries. | The resulting install is **OFF-PIN and UNQUALIFIED**. |
| `INSTALL_CHV_BRIDGE_NAME` | `chvbr0` | Legacy bridge name cleaned up by install/uninstall. | This path does not create the bridge; it removes CHV's legacy bridge and NAT state. |
| `INSTALL_CHV_PLAINTEXT_HTTP` | `0` | Set to `1` on a fresh install to opt out of the D7 default `[http_tls]` listener and serve plain HTTP on `0.0.0.0:8080` (logs a warning; removes `/etc/chv/webui.env`). | Explicit opt-out only; loses HSTS and Secure-cookie guarantees. Preserved configs from an existing install keep their `[http_tls]`/plaintext shape on rerun. |
| `INSTALL_CHV_TLS_CERT` / `INSTALL_CHV_TLS_KEY` | generated CHV-CA-signed pair | Paths to an operator-supplied edge certificate/key pair for `[http_tls]`. | Both must be set together and name readable regular files with parseable, matching, unexpired PEM; the key must not be world-readable. Validated and copied to `/etc/chv/certs/edge.{crt,key}` (cert `0644 root:root`, key `0640 root:chv`); material is never logged. |

`quick-install.sh` also honors the sandbox path overrides `CHV_CONFIG_DIR`,
`CHV_DATA_DIR`, `CHV_LOG_DIR`, `CHV_RUN_DIR`, `CHV_UI_DIR`,
`CHV_MIGRATIONS_DIR`, `CHV_MONITORING_MIGRATIONS_DIR`, `CHV_DB_PATH`,
`CHV_HOST_ETC`, and `CHV_IPTABLES_RULES_V4`. They exist so tests can redirect
writes; changing them on a real host diverges from the packaged systemd units.

`quick-install.sh` has a hard minimum version of `0.4.0`
(`QUICK_INSTALL_MIN_VERSION`). It strips the prerelease suffix before
comparison, so `0.4.0-rc.N` is accepted while `0.3.0` is refused. It has no
offline fallback: if the GitHub API cannot be reached, the run fails.

## Trust and verification

| Install path | What is verified | What is not verified |
|---|---|---|
| `install.sh`, remote tarball | The `.sha256` sidecar is **always required**; a missing or mismatched sidecar is fatal. If a GPG key is configured, the sidecar's `.sha256.sig` (or a `SHA256SUMS.sig` whose `SHA256SUMS` lists the tarball) is required and must validate. | Without a configured key, the install is checksum-only and explicitly **unsigned**: it proves the bytes match the sidecar, not who built or published them. |
| `install.sh`, local tarball | `INSTALL_CHV_TARBALL_SHA256` when set. | GPG is not fetched or checked; unset SHA-256 means no integrity check at all. |
| `install.sh`, local directory | Nothing. | No checksum, signature, or authenticity check; use only a tree you built or verified yourself. |
| `quick-install.sh`, packages | `SHA256SUMS` must contain exactly one matching entry for each of the three expected package files, and every checksum must match. | No GPG or cosign verification. |
| `quick-install.sh`, tarball | The tarball's `.sha256` sidecar. | No GPG or cosign verification. |

Signatures (`SHA256SUMS.sig` and the tarball `.sha256.sig`) are published
from `v0.4.0-rc.10` onward; earlier releases were unsigned. RC releases publish
no cosign signature (the pipeline's cosign path is not configured), and
package-repository metadata is not signed.

To verify signatures out of band, import the release key, check its
fingerprint, and verify the checksum files before installing:

```bash
gpg --import CHV-RELEASE-KEY.asc
gpg --verify SHA256SUMS.sig SHA256SUMS
gpg --verify "chv-<version>-linux-amd64.tar.gz.sha256.sig" \
             "chv-<version>-linux-amd64.tar.gz.sha256"
```

The key, fingerprint, download commands, and expected output are in
[Verify Release Artifacts](../release/verify-release-artifacts.md).

**Firmware and base image.** `install.sh` downloads the pinned Cloud Hypervisor
edk2 UEFI firmware (`ch-97eeb7b09`: `CLOUDHV.fd` on x86_64, `CLOUDHV_EFI.fd` on
aarch64) to `/var/lib/chv/hypervisor-fw` and verifies it against a pinned
SHA-256 **and** expected size. A size or digest mismatch fails the install and
leaves no firmware at the destination.

**Firmware overrides are explicit and recorded.** A firmware file merely
placed at `/root/CLOUDHV.fd` is **ignored**. If no override is configured and
that path exists, the installer warns once that the unchecked file is being
ignored and prints the opt-in:
`INSTALL_CHV_FIRMWARE_OVERRIDE=/root/CLOUDHV.fd`. To install a local image, set
`INSTALL_CHV_FIRMWARE_OVERRIDE` to its path. The value must name the firmware
file itself, not a symlink, directory, or device. Once the variable is
non-empty, a missing, non-regular, symlinked, or unreadable source is **fatal**;
the installer never falls back to the pinned download and silently installs a
different image. The override is hashed, compared with the architecture's pin,
and logged as `matches the pinned firmware` or a loud `CUSTOM/UNVERIFIED`
warning that pinned-firmware qualification does not apply. A matching digest
does **not** make a locally supplied image qualified: an override is not proof
that the image is bootable, tested, or supported, and it does not re-pin the
firmware release.

Every installed firmware writes a root-owned audit record at
`/etc/chv/firmware-provenance.json` (`root:root` `0644`; `/etc/chv` is created
`root:root` `0755` if it does not exist). An existing `/etc/chv` is validated,
never normalised: a non-root owner or a group/other-writable mode aborts the
install with `chown root:root /etc/chv && chmod 0755 /etc/chv` as remediation,
because either condition lets another user replace the record. The record is
deliberately **not** under `/var/lib/chv`: that tree is owned by the `chv`
service user, so a record stored there would be writable and replaceable by the
user whose firmware it describes. The JSON is built and digested in a root-only
`mktemp -d` stage outside `TMPDIR`, then installed through the same
unlink/exclusive-descriptor writer as the firmware, so a symlink at the
provenance path is replaced rather than followed. ASCII control bytes in
recorded values are escaped as JSON escapes (`\t`, `\n`, `\r`, or `\u00XX`),
and every interpolated value must be valid UTF-8; a path containing invalid
bytes aborts before the firmware is replaced instead of writing an unparseable
record.

The installer stages and validates the new provenance payload, then removes any
existing record, **before** replacing the firmware it describes. It then
installs the firmware and finally installs the staged provenance. If the
firmware write or the provenance install fails, the install aborts and leaves
**no** provenance file rather than an old record beside a new image; the
tracked root-only firmware download temp is removed on every failure and EXIT
path. The
record contains at least `source` (`local-override`, `pinned-download`, or
`pinned-existing`), `source_path`, `firmware_path`, `size_bytes`, `sha256`,
`pinned_sha256`, `pin_match`, `firmware_asset`, `firmware_release`,
`firmware_url`, and `installed_at_unix`. The `pinned-existing` path records the
size, digest, and inode observed through the held descriptor, not the
architecture constants, and revalidates that inode immediately before writing
the record; a swap in that window aborts instead of writing `pin_match: true`
for bytes the installer did not verify. Provenance is point-in-time audit
evidence. Nothing in the runtime currently enforces it, and the firmware image
itself remains `chv`-owned and replaceable.

An existing `/var/lib/chv/hypervisor-fw` is re-verified on every run: it is
opened once and its type, size and digest are checked through that held
descriptor. It is kept only when it already has the exact service metadata
(`chv:chv` `0644`); the keep path performs no `chown`/`chmod` at all, so a
pathname swapped before or during the check cannot redirect a privileged
operation and a matching but wrongly-owned/moded file is simply reinstalled. If
it does not match (for example the legacy 134536-byte
rust-hypervisor-firmware artifact from an older install) the installer replaces
it with the verified pinned download, written through an exclusive (O_EXCL)
descriptor: the destination is unlinked, recreated exclusively, written, and
its expected size and digest verified through the open descriptor before the
inode is chowned/chmodded. Failure messages print only the expected size/digest,
never bytes read back from the `chv`-writable pathname. After close the installer
compares the destination inode identity only — it never reopens that pathname
for size or digest — and fails closed if the inode changed during the write.
The `chv`-writable data directory therefore has no staging path to rename or
replace. If that replacement cannot be downloaded and verified, the install
aborts with an explicit error rather than keeping an unknown firmware. On a
host with no firmware, a failed download still only
warns; VMs that request firmware then fail to start with
`firmware not found: /var/lib/chv/hypervisor-fw`.

An explicit override uses the same exclusive writer. The installer passes the
size and digest it recorded into the writer, so the installed bytes are
verified against the values in the provenance record and a source swapped
between hashing and copying fails closed. Symlinks at the firmware destination
are replaced as links, never written through.

`scripts/quick-install.sh` provisions the same artifact through the same
contract: it pins `ch-97eeb7b09` / `CLOUDHV.fd` / 4194304 bytes / the SHA-256
above, keeps a pin-identical file only when it already has `chv:chv` `0644`
(metadata check, no privileged operation), and replaces a mismatch through the
same exclusive-descriptor write with descriptor-side size/digest verification
and a post-close inode check, aborting if a replacement cannot be verified. The pin is
the x86_64 asset, so quick install warns and skips firmware provisioning on
non-amd64 hosts instead of installing a wrong-architecture file; it does not
honour `INSTALL_CHV_FIRMWARE_OVERRIDE` (that is an `install.sh` escape hatch).

Firmware boot is UEFI: the image must carry an EFI system partition and a
bootloader. Images that only have a BIOS boot partition need explicit
direct-kernel boot; there is no silent fallback between firmware and
direct-kernel modes. The Ubuntu noble base image
is downloaded from `cloud-images.ubuntu.com` and is checked only when
`INSTALL_CHV_BASE_IMAGE_SHA256` is set; an existing
`/var/lib/chv/images/ubuntu-noble-amd64.img` is reused and verified when that
digest is set.

## Version and asset naming

| Form | Stable | RC example (`v0.4.0-rc.23`) |
|---|---|---|
| Git tag | `vX.Y.Z` | `v0.4.0-rc.23` |
| Installed package version (deb and rpm) | `X.Y.Z` | `0.4.0~rc.23` |
| GitHub asset filename version | `X.Y.Z` | `0.4.0.rc.23` |
| Tarball | `chv-X.Y.Z-linux-amd64.tar.gz` | `chv-0.4.0-rc.23-linux-amd64.tar.gz` |
| Debian package | `chv-<name>_X.Y.Z_amd64.deb` | `chv-controlplane_0.4.0.rc.23_amd64.deb` |
| RPM package | `chv-<name>-X.Y.Z-1.x86_64.rpm` | `chv-controlplane-0.4.0.rc.23-1.x86_64.rpm` |

GitHub replaces characters outside `[A-Za-z0-9._-]` with `.`, so the published
filename uses `.rc.N` while the package's internal version keeps `~rc.N` for
correct prerelease ordering. See the
[versioning policy](../release/versioning-policy.md).

## Re-run vs `--wipe`

| Situation | Plain `install.sh` re-run | `install.sh --wipe` |
|---|---|---|
| No persistent data | Allowed; replaces replaceable artifacts (binaries, configs, UI, cache). | Unnecessary; performs a teardown first. |
| Existing VMs, volumes, or database — keep them | **Refused.** | **Destroys VM, volume, and database state.** Do not use. Imported files under `/var/lib/chv/images` are preserved. |
| Existing deployment — rebuild acceptable | **Refused.** | Allowed after backing up anything you need. This is not an in-place upgrade: VM runtime state, volumes, the control-plane database, and `/etc/chv` are lost. |
| Existing `quick-install.sh` deployment | Not the right tool; use `quick-install.sh` for an in-place artifact upgrade or `--uninstall`. | A rebuild would discard the quick-install config and data. |
| Failed install with partial persistent data | **Refused.** | The documented recovery path, after capturing logs. |

`install.sh` has no in-place upgrade mode. A plain re-run either replaces
replaceable artifacts (when no persistent data exists) or refuses; a rebuild
with `--wipe` loses VM, volume, database, and `/etc/chv` state. Package
upgrades preserve data only on package-installed hosts. The quick installer
upgrades in place only on a host it configured; taking over an `install.sh`
host with `--force` leaves the old nginx edge and `/opt/chv` tree in place.

## Mode differences

| Property | `install.sh` | `quick-install.sh` |
|---|---|---|
| Purpose and tier | Qualified production installer; the candidate is not qualified until its Stage C window completes. | Lab path; `[CONTAINER-VERIFIED]`. |
| Artifact | Release tarball only. | `.deb`/`.rpm` preferred; tarball fallback. |
| UI | Control-plane binary serves the UI and same-origin BFF `/ws/vms/...` route on loopback `:8080` behind the proxy-only nginx TLS edge `:443` (`:80` 301 redirect); basic UI/API can use binary `[http_tls]`, but browser and `chvctl` serial console/boot-log require the installed edge (#1345). | Control-plane binary serves basic WebUI/API directly with `[http_tls]` on `0.0.0.0:443`; the same-origin BFF `/ws/vms/...` route exists, but browser and `chvctl` serial console/boot-log require the installed proxy-only nginx TLS edge (#1345). |
| TLS / edge | HTTPS edge on `:443` by default (TLSv1.2/1.3, HSTS, `CHV_COOKIE_SECURE=1`); CHV CA + service certs + CHV-CA-signed edge cert or supplied cert/key. | HTTPS listener on `:443` by default (HSTS, `CHV_COOKIE_SECURE=1`); CHV CA + service certs + CHV-CA-signed edge cert or supplied cert/key; no nginx edge proxy. Explicit `INSTALL_CHV_PLAINTEXT_HTTP=1` opt-out serves plain HTTP on `0.0.0.0:8080`. |
| `/ws/` console | nginx proxies `/ws/vms/{node_id}/{vm_id}/console` unchanged to the BFF on `127.0.0.1:8080`; the BFF bridges over existing agent mTLS gRPC/UDS (no new node port, `console_bind` loopback `127.0.0.1:8444`). Managed relay gated on manually provisioned hardened ticket signing keys + node `console.rpc-v1`; legacy `/etc/nginx/conf.d/chv-console-backends.conf` `$ws_backend` direct-agent map is deprecated, preserved on reruns, and requires `console_legacy_direct_enabled = true` opt-in. | Route exists on the binary listener, but direct `[http_tls]` supports basic WebUI/API only; browser and `chvctl` serial console/boot-log require the installed proxy-only nginx TLS edge (#1345). Managed relay remains default-off/unqualified and is not enabled or qualified by the edge; gated on manually provisioned hardened ticket signing keys (`console_ticket_signing_key_path` / `console_ticket_verify_key_path`) + node `console.rpc-v1` (installer does not generate or configure those keys). |
| Seeded resources | Admin, bootstrap token, default network, `dev-vm-1`. | Admin and bootstrap token; no network, VM, or base image. |
| `chvctl` | Not installed. | Installed. |
| Re-run | Refuses with persistent data; `--wipe` for a rebuild. | Upgrades in place; `--force` for a foreign layout. |
| Removal | `--wipe` (destructive teardown/rebuild); no data-preserving uninstall. | `--uninstall` (keeps data) or `--uninstall --purge`. |

**Exposure warning.** `quick-install.sh` serves basic WebUI/API (UI, admin
login, API) over HTTPS on `0.0.0.0:443` by default, with no nginx edge proxy.
The same-origin BFF `/ws/vms/...` route exists on the listener, but browser
and `chvctl` serial console and boot-log access require the installed
proxy-only nginx TLS edge (#1345); the managed console relay remains
default-off and unqualified, is not enabled or qualified by the edge, and
stays gated until hardened console-ticket signing keys are manually
provisioned (the installer does not generate or configure them) and the
owning node advertises `console.rpc-v1`. `console_bind =
"127.0.0.1:8444"` remains loopback-only and must never be exposed. Only an
explicit `INSTALL_CHV_PLAINTEXT_HTTP=1` opt-out on a fresh install falls back
to plain HTTP on `0.0.0.0:8080`; never expose that plaintext listener to
untrusted networks. Preserved configs from pre-D7 installs remain plaintext
on rerun.
See
[DEPLOYMENT.md § Serving the Web UI in package mode](../DEPLOYMENT.md#serving-the-web-ui-in-package-mode).

## Ports

| Port | Service | Notes |
|---|---|---|
| `80` | nginx plaintext redirect | `install.sh` only; returns 301 to HTTPS under the D7 default. |
| `443` | Default HTTPS UI/API | `install.sh`: nginx TLS edge. `quick-install.sh`: binary `[http_tls]` listener (no nginx). |
| `8080` | HTTP / BFF | `install.sh`: loopback behind nginx (plaintext upstream only). `quick-install.sh`: only on explicit `INSTALL_CHV_PLAINTEXT_HTTP=1` opt-out or preserved plaintext config. |
| `8443` | gRPC | Control plane. |
| `8444` | Agent console | Loopback default via `console_bind = "127.0.0.1:8444"`; legacy/local direct WebSocket + legacy boot-log HTTP only, not part of the managed remote path. **Must not be exposed**; direct `:8444` access is legacy/opt-in. The legacy `/etc/nginx/conf.d/chv-console-backends.conf` map is deprecated; managed nginx proxies `/ws/vms/...` unchanged to the BFF on `127.0.0.1:8080` instead. Remote console/boot-log use the existing management mTLS gRPC (`[agent.grpc]`, default `:9443`) on multi-host or the existing Unix socket on single-host, bridged by the BFF — no new node port. Restrict only existing management mTLS `:9443` to the control-plane/management network; never open `8444` remotely for this feature (ADR-029). |
| `9103` | Control-plane metrics | Loopback listener. |
| `9901` | Agent metrics | Loopback listener. |
| `9101` | `chv-stord` metrics | `metrics_bind` loopback listener. |
| `9102` | `chv-nwd` metrics | `metrics_bind` loopback listener. |

## See also

- [Quickstart](quickstart.md) — the canonical step-by-step install.
- [Deployment guide](../DEPLOYMENT.md) — manual deployment and service detail.
- [Install from a GitHub release](from-github-release.md) — tarball and
  offline paths.
- [Uninstall CHV](uninstall.md) — package and installer removal paths.
- [Verify release artifacts](../release/verify-release-artifacts.md).
- [Current release status](../release/current-status.md).

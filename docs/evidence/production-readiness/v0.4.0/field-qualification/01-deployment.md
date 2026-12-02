# 01 — Deployment (Stage C window start)

**Campaign:** `v0.4.0` field qualification (Prompt 06)
**Host label:** `field-host-1`
**Artifact:** `v0.4.0-rc.10` (published; window terminated 2026-12-02, see
below)
**Window opened:** 2026-12-01T11:08:50Z (start of the clean install; pre-flight
began 33 s earlier)
**Window terminated:** 2026-12-02 by finding
[#798](https://github.com/o3kio/chv/issues/798) (§6.9 state divergence that
does not self-heal). The 21-day clock restarts on the `v0.4.0-rc.11` clean
install.

This is the deployment the 21–30 day Stage C window runs on. It was installed
from the published rc.10 artifacts only; there were no source builds, local
patches, or unreleased images.

## Entry-gate checklist

| Precondition (plan §3 Stage C) | Evidence |
|---|---|
| Reference profile approved and merged | `00-profile-and-host.md` on `main`; host record and artifact identity tables |
| Campaign plan merged | `docs/plans/2026-11-05-v0.4.0-field-qualification.md` on `main`, including the 2026-11-30 (rc.10 base) and 2026-12-01 (static IPAM + drill results) amendments |
| Field host provisioned, recorded, not the shared CI runner | `field-host-1`: AMD EPYC 9554P, 16 vCPU, 31 GiB, `/dev/kvm` present (`svm`); the shared `chv-kvm` CI runner is a different host |
| §6.9 acceptable-limitation and termination lists agreed | The merged §6.9 lists are unchanged; no new limitation was added at window open |

## Published artifact identity

| Item | Value |
|---|---|
| Tag | `v0.4.0-rc.10` (annotated tag object `72e528670bcd83ce3f17a2792529b549d5af248f`) |
| Tag commit | `2ed17803b02125c2be94ba02d0e0c4c3de0f1b48` |
| `VERSION` | `0.4.0` |
| Tarball | `chv-0.4.0-rc.10-linux-amd64.tar.gz` sha256 `6a3e7156d0e104f3444901abc978a773561d87a485a0f353448666d17fae81bf` |
| Tarball sidecar | `…tar.gz.sha256` sha256 `8589ae65…`; GPG signature by `0F0F4FC430EE3A2D5D3233A8D5AEB88E373E9107` verified |
| `SHA256SUMS` | `ffb3e7774f52d6b5f025ef0e466d3ae4455fc49afc693a975994d93cabc648a1`; 8/8 listed package assets verified; its detached signature `SHA256SUMS.sig` (sha256 `c1815cdf…`) verified |
| Installer | `install.sh` from the tarball, sha256 `e96fe28163edf4e834b24b3460703839ca78b64b2aac3013a5f0f732cce1c422` |

The tarball is covered by its own signed sidecar, not by `SHA256SUMS` (which
lists the eight `.deb`/`.rpm` package assets). Both were verified before the
install.

Two capture labels need reading carefully. The preflight script records
`window_open_utc=2026-12-01T11:08:17Z` because it derives the planned close
from its own start; the canonical window open is the install start
2026-12-01T11:08:50Z (33 s later), recorded in `window-open-utc.txt` and in the
install log. Its `firmware_pin_in_installer=` line is empty because the grep
ran before the tarball was extracted; the pin equality was then verified
against the extracted `install.sh` (`FIRMWARE_SHA256`) and the installed
`/var/lib/chv/hypervisor-fw`.

## Host (redacted)

| Item | Value |
|---|---|
| OS / kernel | Ubuntu 24.04.5 LTS, `6.8.0-142-generic`, x86_64 |
| CPU | AMD EPYC 9554P, 16 vCPU visible, `svm` present |
| `/dev/kvm` | present, read-write |
| Memory / swap | 33,650,970,624 B (31.3 GiB) / 0 B |
| Root disk | `/dev/sda1` ext4, 527.5 GiB, 397.7 GB available at window open |
| CHV data disk | `/dev/sdc` 100 GiB blank (not used at window open) |
| CPU virtualization | KVM guest with nested virtualization (recorded in `00-profile-and-host.md`) |
| Firmware | `/root/CLOUDHV.fd` sha256 `50e2c9c5…fdb5`, equal to the release's pinned `FIRMWARE_SHA256`; the installer's documented local override |
| Base image | `/root/ubuntu-noble-amd64.img` sha256 `3264d65d…e19362`, pinned via `INSTALL_CHV_BASE_IMAGE_SHA256` |
| Pre-existing nftables | 7 base `ip`/`ip6` tables + the non-CHV `inet chvtest` table from the host baseline |
| Co-resident non-CHV | libvirt `virbr0`, its `netns-<uuid>` namespaces and its dnsmasq; untouched, outside CHV residue scope |
| Outside CHV scope, disclosed | two read-only `nbd0p1`/`nbd0p15` mounts under `/tmp/opencode/` and `/boot/efi` from an earlier operator image-inspection session; left untouched and not part of the CHV baseline |

## Clean install from the published tarball

Command, from the extracted release directory:

```bash
INSTALL_CHV_BASE_IMAGE_SHA256=3264d65d…e19362 ./install.sh --wipe
```

with seeding enabled (the default). Result:

- `install_rc=0`.
- The seeded `default` network was created through the API and materialized by
  `chv-nwd`; the installer's post-attach single-owner gate passed **after** the
  dev VM attach (`Verified exactly one owner of the default gateway 10.200.0.1
  (br-3826f7967302)`), which is the rc.9 ordering defect that rc.10 fixes.
- `chv-controlplane` `/health` returned OK; the node reached `TenantReady`
  within 1 s; schema version 71; no `chv*` dpkg packages (tarball install).
- Exactly one owner of `10.200.0.1`: 1 CHV bridge, 1 tap, 1 netns.
- Four units active with `NRestarts=0`; agent sandbox keeps `DeviceAllow=/dev/net/tun rw` and `/dev/kvm rw`.

**Qualification (O-3, [#797](https://github.com/o3kio/chv/issues/797)):** the
wipe removed `controlplane.db*`, VM data, storage and the node identity, but
not `/var/lib/chv/monitoring/`. `monitoring.db` was born 2026-12-01 09:30:31Z
(before the 11:08:50Z wipe) and retained 33,956 samples for the retired drill
node `299d50b5-…`. The control-plane deployment was clean; the monitoring store
was not. Telemetry only, no authority or data effect.

Installed identity:

| Item | Value |
|---|---|
| Binaries | `chv-controlplane`/`agent`/`stord`/`nwd` `0.4.0 (commit 2ed17803, build 2026-11-30, channel stable)` |
| Node row version | `0.4.0` (base version, as documented) |
| Cloud Hypervisor | `cloud-hypervisor v53.0`, binary sha256 `448af3d4…9ecc` |
| Firmware on host | `/var/lib/chv/hypervisor-fw` sha256 `50e2c9c5…fdb5` |
| Base image on host | `/var/lib/chv/images/ubuntu-noble-amd64.img` sha256 `3264d65d…e19362` |
| `chvctl` | not installed by the tarball path (`bin/chvctl` is in the tarball); known packaging limitation recorded in `00-profile-and-host.md` |

### Cleanup proof (documented complete-removal path)

Before the wipe, the drill deployment carried an orphan nft table
`chv-2b8469abd3efcfd4ea38aaf6a00013a7`. It was **not** the rc.1 source network:
it was drill 03's second `--wipe` deployment (same network id and bridge
`br-2b8469abfc18`, VM `a8f7ccf4…`). Drill 04's manual pre-clean removed that
deployment's bridge, tap and netns, but not its nft table, and then removed
`/var/lib/chv`, which dropped the network's DB row. rc.1's installer has no
nft-derived cleanup and does not know about the table, and the rc.1 `default`
network it created was a different id (`8e0425e2…`), which the rc.10 nwd then
adopted. So the table was orphaned by the operator's manual inter-drill
teardown plus the older installer's weaker cleanup — drill residue, not
upgrade-path residue.

`install.sh --wipe` derives network ids from the database **and** from CHV-owned
nft tables and netns, so it removed the table even though its DB row was gone:
10 nft tables before, 9 after (7 base + `chvtest` + the new `chv-3826f796…`).
The transcript and the drill-log citations are in
[`01b-pre-window-residue.txt`](artifacts/09-stage-c-window-open/01b-pre-window-residue.txt).
The install transcript's inline `orphan_nft_note=` line was written at capture
time and repeats the earlier misattribution; the verified provenance above
supersedes it, and the transcript itself is left unedited.

Disposing of the drill deployment at the start of the window also removed its
three VM rows (the upgrade VM, the `Deleted` delete-probe tombstone and the
post-upgrade VM): the run script stopped the units and terminated the two live
VMM processes first, then `--wipe` removed the persistent rows and network
objects.

## First-login rotation, explicit start, guest addressing

- Bootstrap login returned `must_change_password=true`; the password was
  rotated (HTTP 200), the token revoked, and the re-login succeeded with
  `must_change_password=false`.
- `vms/create` had already defined and spawned the dev VM during seeding; the
  documented explicit `vms/mutate start` was still required and returned
  `accepted`, with `power_state=Running` within 1 s.
- Console `login:` appeared 20 s after the start.
- Guest addressing is the product's static IPAM path: `dhcp4: false`,
  `10.200.0.168/24` on the seed `network-config`, persisted reservation
  `02:dd:5d:19:5b:52,10.200.0.168` in
  `/var/lib/chv/nwd/dhcp/dnsmasq-3826f796….hosts`. The dnsmasq `.leases` file is
  0 bytes, which is expected on this path (2026-12-01 amendment).

## Baseline resource snapshot (window day 1)

Captured at 2026-12-01T11:10:03Z:
[`deployment-baseline-day1.txt`](artifacts/09-stage-c-window-open/deployment-baseline-day1.txt).

| Metric | Baseline |
|---|---|
| Unit restarts | 0 / 0 / 0 / 0 |
| Memory (CP / agent / stord / nwd) | 39.3 MB / 521.8 MB / 1.93 GB / 3.1 MB |
| Open fds (CP / agent / stord / nwd) | 30 / 27 / 12 / 11 |
| DB + WAL | 1,060,864 B + 350,232 B |
| Rows | 1 VM, 1 volume, 1 network, 1 user; agent 2 attachments, 2 operations |
| Processes | four daemons + one `cloud-hypervisor` (PID 998584) |
| Network objects | 1 bridge, 1 tap, 1 netns, 9 nft tables (52 rule lines) |
| `/var/lib/chv` | 12,644,050,919 B |

## Day-1 findings and disclosures

- **O-1 (observability, filed):** the default network is working, but
  `network_observed_state` has no row, `network_desired_state` stays
  `Pending`, `/v1/overview` reports `networks_healthy: 0`, and the network list
  reports `health: "unknown"`. The agent tick does build and send
  `NetworkStateReport` (`cmd/chv-agent/src/main.rs`), and the control-plane
  handler persists it, but only from the agent's cached `network_fragments`,
  which nothing on the create path ever populates: the BFF inserts the network
  rows and `NodeApiClient::apply_network_desired_state` has no production
  caller. The producer is starved, not missing. Filed as
  [#794](https://github.com/o3kio/chv/issues/794). Workaround for the field
  window: verify the network from the reservation file, guest console address,
  and nft/bridge state. Non-blocking; it does not affect the data plane.
- **O-2 (observability, filed):** 60 s node-metric ingest and the 60 s
  monitoring maintenance pass collide on the same SQLite store
  (`database is locked`, SQLite codes 5 and 517). 540 + 58 WARNs in the first
  ~28 h, bursty; no missing minute buckets and the agent retries. Telemetry
  delay/noise only. Filed as [#796](https://github.com/o3kio/chv/issues/796).
- **O-3 (release hygiene, filed):** `install.sh --wipe` does not remove
  `/var/lib/chv/monitoring/`, so retired-node telemetry survives a "clean"
  wipe (see the qualification above). Filed as
  [#797](https://github.com/o3kio/chv/issues/797). Workaround:
  `rm -rf /var/lib/chv/monitoring` around the wipe.
- **O-4 (observability, filed):** `/v1/overview` reports `vms_running: 0`
  whenever agents report `health_status = 'Unknown'` (always, in the
  core-managed profile), and VM `power_state` is the desired projection. The
  API cannot answer "is this VM running?"; use the guest console/ping or
  `vm_observed_state`. Filed as
  [#799](https://github.com/o3kio/chv/issues/799). This is also how the day-2
  lifecycle divergence stayed invisible.
- **Day 2 terminated the window (#798).** A stop and a start accepted 31 ms
  apart left the VM stopped while the CP reported `Running`: the stop's first
  dispatch lost the agent's resource-version race, its +10 s retry applied the
  superseded stop after the newer start, and both operations recorded
  `Succeeded`. Nothing re-drives desired-vs-observed, so it did not self-heal.
  §6.9/§6.10 terminate the rc.10 window; see
  [`02-operations-log.md`](02-operations-log.md) day 2 for the timeline and the
  fix basis for rc.11.
- **Installer prints a recurring ~25–30 s `WARN ... failed to fetch fabric
  identity from nwd ... fabric provider is disabled` while the fabric overlay
  is off. Log noise, not an error path; noted for the observability matrix.
- **Inter-drill residue** described above: drill 03's rc.10 network table
  survived drill 04's manual teardown because the old installer does not clean
  orphan nft tables, and `--wipe` removed it. Recorded here rather than treated
  as a cleanup failure; it is not upgrade-path residue and is not fed to that
  list.
- **Tarball packaging:** the tarball contains `bin/chvctl` but `install.sh`
  installs only the four service binaries; the CLI is unavailable at
  `/usr/bin/chvctl` after a tarball install. Already recorded as a known
  packaging limitation; the field window uses the API/WebUI, and the CLI can
  be run from the extracted release directory.
- **Operator tooling:** a read-only daily snapshot unit,
  `chv-field-evidence-daily.timer` (07:17 UTC, persistent), appends one
  health block per day under `artifacts/stage-c/logs/` on the host. It is
  outside CHV and never mutates deployment state; the curated daily entry goes
  to `02-operations-log.md`.
- **Timer/clock:** all evidence timestamps are UTC from the same host clock;
  no clock step was applied during the install.

## Evidence files

| File | Contents |
|---|---|
| [`01-stage-c-preflight.log`](artifacts/09-stage-c-window-open/01-stage-c-preflight.log) | Host/artifact pre-flight capture (redacted) |
| [`01b-pre-window-residue.txt`](artifacts/09-stage-c-window-open/01b-pre-window-residue.txt) | Orphan nft table before/after the documented cleanup |
| [`02-stage-c-window-install.log`](artifacts/09-stage-c-window-open/02-stage-c-window-install.log) | Full clean-install, bring-up, rotation, start and guest-addressing transcript |
| [`deployment-identity-day1.txt`](artifacts/09-stage-c-window-open/deployment-identity-day1.txt) | Installed binary/hypervisor/firmware/image identity |
| [`deployment-baseline-day1.txt`](artifacts/09-stage-c-window-open/deployment-baseline-day1.txt) | Baseline resource and topology snapshot |
| [`daily-2026-12-01.txt`](artifacts/09-stage-c-window-open/daily-2026-12-01.txt) | Day-1 daily health check |
| [`daily-2026-12-02.txt`](artifacts/09-stage-c-window-open/daily-2026-12-02.txt) | Day-2 daily health check (relabelled calendar day) |
| [`03-stage-c-day2-workload.log`](artifacts/09-stage-c-window-open/03-stage-c-day2-workload.log) | Day-2 weekly-style batch transcript |
| [`day2/`](artifacts/09-stage-c-window-open/day2/) | Batch JSON state, controlled race diagnosis, policy snapshot |
| [`termination/`](artifacts/09-stage-c-window-open/termination/) | Small termination snapshots committed; DB dumps/journal retained on the host |
| [`scripts/`](artifacts/09-stage-c-window-open/scripts/) | The exact scripts used |

# README screenshot harness

This directory captures the public screenshots in
[`docs/assets/readme/`](../../docs/assets/readme/) from the real SvelteKit UI and
the real Rust BFF. It never uses the mock BFF.

The capture uses a disposable copy of a real control-plane SQLite database. The
copy is sanitized in place: display names become neutral demo names, NIC
addresses move to documentation ranges, timestamps move into the capture
window, and a loopback-only capture admin is added. The source database is
opened read-only and is never modified.

## What is real

| Layer | Source |
|---|---|
| Web UI | Built SvelteKit app from `ui/build` |
| BFF / API | Real `chv-controlplane` binary and production migrations |
| VM, topology, event, and node rows | Real rows from a local control-plane database, renamed for the demo |
| Serial console | Real WebSocket path through the proxy to `chv-agent` |
| Network observed state | Absent on purpose — #794 records that the control plane does not report it yet |

The README caption must keep saying the screenshots are a demo environment with
example data. Do not present them as a customer deployment.

The hero hides the dashboard's operation rail and fleet briefing by default.
Both are removable panels in the UI, and hiding them keeps the layout wide for
the topology. The top "Running Workloads" counter is the accurate
`inventory.vms` count; set `CHV_CAPTURE_SHOW_BRIEFING=1` if you want the
observed-known "Workload Posture" card in the frame too.

## Requirements

- Linux with `bash`, `curl`, `python3`, and `node` on `PATH`.
- Python `bcrypt` (or `htpasswd` from `apache2-utils`).
- A built UI at `ui/build` (`cd ui && npm ci && npm run build`).
- Playwright installed under `ui/` (`npm ci`).
- A real control-plane database, normally `/var/lib/chv/controlplane.db`.
- A reachable agent on loopback for the serial-console shot.
- Either a dev-feature `chv-controlplane` binary (`CHV_ALLOW_INSECURE=1`) or TLS
  certificates in `/etc/chv/certs`.

## Usage

```bash
# Capture into a fresh mktemp directory
CHV_SOURCE_DB=/var/lib/chv/controlplane.db scripts/screenshots/run.sh

# Capture and copy the four PNGs into docs/assets/readme/
CHV_SOURCE_DB=/var/lib/chv/controlplane.db scripts/screenshots/run.sh --publish

# Keep the work directory for inspection
CHV_SOURCE_DB=/var/lib/chv/controlplane.db CHV_CAPTURE_KEEP=1 scripts/screenshots/run.sh
```

`run.sh` stops its control plane and proxy on exit, including on failure. It
reads an explicitly named `CHV_CAPTURE_DIR` only when that directory is empty,
and removes the work directory on exit unless `CHV_CAPTURE_KEEP=1`. It checks
the four loopback ports before starting and never reuses a stale listener.

### Environment

| Variable | Default | Purpose |
|---|---|---|
| `CHV_SOURCE_DB` | required | Source control-plane SQLite file |
| `CHV_CAPTURE_DIR` | mktemp under `TMPDIR` | Empty disposable work directory |
| `CHV_CAPTURE_KEEP` | `0` | `1` keeps the work directory on exit |
| `CHV_CAPTURE_HTTP_PORT` | `18080` | BFF HTTP port |
| `CHV_CAPTURE_GRPC_PORT` | `18443` | BFF gRPC port |
| `CHV_CAPTURE_METRICS_PORT` | `19103` | BFF metrics port |
| `CHV_CAPTURE_PROXY_PORT` | `18081` | Capture proxy port |
| `CHV_AGENT_ADDR` | `127.0.0.1:8444` | Loopback agent for the console WebSocket |
| `CHV_CONTROLPLANE_BIN` | auto-detected | `chv-controlplane` binary |
| `CHV_ALLOW_INSECURE` | inferred | `1` for a dev-feature build |
| `CHV_CERTS_DIR` | `/etc/chv/certs` | TLS material for a release build |
| `CHV_UI_DIR` | `ui/build` | Built UI directory |
| `CHV_CAPTURE_USER` | `screenshots` | Demo admin username |
| `CHV_CAPTURE_PASS` | generated | Demo admin password |
| `CHV_CAPTURE_SKIP_CONSOLE` | `0` | `1` skips the console shot |
| `CHV_CAPTURE_SHOW_RAIL` | `0` | `1` keeps the dashboard operation rail |
| `CHV_CAPTURE_SHOW_BRIEFING` | `0` | `1` keeps the dashboard fleet briefing |
| `CHV_CAPTURE_NOW` | current time | Fixed UTC capture time (`2026-12-04T12:00:00Z`) |
| `CHV_JWT_SECRET` | agent config | Console signing secret |

## Output and publish

`run.sh` writes four 1600×1000 PNGs:

- `dashboard-dark.png`
- `vm-detail-dark.png`
- `architectures-dark.png`
- `vm-console-dark.png`

`--publish` copies them to `docs/assets/readme/`. When
`CHV_CAPTURE_SKIP_CONSOLE=1`, it removes the existing `vm-console-dark.png`
instead of publishing a stale one. Update
[`PROVENANCE.md`](../../docs/assets/readme/PROVENANCE.md) in the same change with
the version, commit, capture time, and any visible limitations.

## Social preview

GitHub's 1280×640 repository social preview card is composed from the same real
assets, not from new imagery:

```bash
node scripts/screenshots/social-preview.mjs
```

The script renders `chv-wordmark.svg` and `dashboard-dark.png` with Playwright
(Chromium, dark theme, fixed 1280×640 viewport, animations disabled) and writes
`docs/assets/readme/social-preview.png`. It resolves Playwright from `ui/` and
works from any directory. Rendering is deterministic on the same host and font
set; other hosts can differ in text rasterization. Re-run it after republishing
`dashboard-dark.png` so the card matches the current capture.

GitHub has no API for the repository social preview. Upload the PNG manually:
**Settings → General → Social preview → Edit → Upload an image**, then confirm
the card appears in a link preview.

## Refresh procedure

1. Rebuild the UI (`cd ui && npm ci && npm run build`).
2. Run the harness twice with the same `CHV_CAPTURE_NOW` into fresh work
   directories. Compare file names, dimensions, and bytes; with the fixed clock
   the PNGs should be byte-identical on the same host.
3. Run with `--publish`, update `PROVENANCE.md`, and inspect every image for
   real names, addresses, tokens, or unexpected state.
4. Run `make docs-check` and `git diff --check`.
5. Review the images against the current issue list — especially #794 (network
   observed state) — before publishing.

## Security notes

- The proxy and control plane listen on loopback only. `CHV_AGENT_ADDR` must
  resolve to loopback or the script refuses to start.
- The work directory is created with `umask 077`; the database copy, config,
  logs, and session data are owner-only.
- The generated password and JWT secret stay in the disposable work directory.
  The JWT fallback is random per run, never a repository constant.
- The source database is copied with SQLite's backup API in read-only mode.
- The work directory is removed on exit by default. Use `CHV_CAPTURE_KEEP=1`
  only when you need the logs locally, and never commit its contents.

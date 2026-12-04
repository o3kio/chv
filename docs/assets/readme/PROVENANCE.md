# README screenshot provenance

Every image in this directory was captured from the real CHV control plane and
the real SvelteKit Web UI by [`scripts/screenshots/run.sh`](../../../scripts/screenshots/run.sh).
The harness does not use the mock BFF.

The fleet rows come from a disposable, read-only copy of a local
`/var/lib/chv/controlplane.db`. Display names, volume names, network names, NIC
addresses, and timestamps are normalized for the demo; the underlying VM, node,
event, and topology rows are real. The capture admin user is local to the
disposable copy. The "Production Web Tier" draft is a copy of the shipped
`starter-03-three-tier-web` topology with demo metadata.

## Capture record

| Field | Value |
|---|---|
| Capture date | 2026-12-04T12:00:00Z (fixed clock) |
| CHV version | `VERSION` 0.4.0; candidate `v0.4.0-rc.12` (not qualified) |
| Capture source commit | `dcfe7c70`, based on `main` at `14c24554` |
| Operator | Maintainer, via the checked-in harness |
| Command | `CHV_SOURCE_DB=/var/lib/chv/controlplane.db CHV_CAPTURE_NOW=2026-12-04T12:00:00Z scripts/screenshots/run.sh --publish` |
| UI | `ui/build` from the same checkout |
| Browser | Playwright Chromium, 1600×1000 CSS pixels, dark theme, `en-US`, UTC |
| Reproducibility | Fixed-clock runs matched in filenames, dimensions, and content. Some runs differed only in two subpixel antialiasing values on the 32×32 sidebar logo. Re-running later can change content if the live source rows change. |
| Source database mode | SQLite backup API from a read-only connection; the source is never written |
| Work directory | Created with `umask 077`, removed on exit; the database copy and config are owner-only |

## Per-image record

| Image | Route | What it shows | Normalization | Known limitations |
|---|---|---|---|---|
| `dashboard-dark.png` | `/` | Fleet summary, live topology canvas, workload and alert posture | Node, VM, volume, and network display names replaced with demo names | One host is shown because CHV is single-host today. Fleet CPU and memory show `—` because monitoring is disabled for the capture; no values were invented. Active operations are `0` at capture time. Network observed state is absent (#794). |
| `vm-detail-dark.png` | `/vms/{vm_id}` | Running VM `api-01`, desired state, allocation, resource overview | VM display name replaced; NIC IP/MAC set to documentation values; requester fields set to `admin` | Safety integrity is `Unknown` because the agent does not report observed VM health yet. The real VM ID is visible in the header; it is not a secret. |
| `architectures-dark.png` | `/architectures/demo-web-tier-draft` | Draft three-tier topology in the Architecture Designer | Draft metadata is demo data over a copy of the shipped starter graph; drift reports removed | The draft is intentionally left as a draft; it is not a validated or applied topology. |
| `vm-console-dark.png` | `/vms/{vm_id}?tab=console` | Live serial console of `api-01` at the Ubuntu login prompt | VM display name replaced | The guest hostname is the VM ID because the demo image was not customized. No credentials were entered. |

## Committed image hashes

SHA-256 of the checked-in files on `main` at merge commit `7093ebc8`:

| File | SHA-256 |
|---|---|
| `dashboard-dark.png` | `4f593e74beee5d8ab871e8e8e95b967ea1f73645bd5d7b92156b21614d281b46` |
| `vm-detail-dark.png` | `7e7cf2b379b2bffa68d01625e8622d59378c8bd3d2dd18873d4a0c18b88518d6` |
| `architectures-dark.png` | `f16471e44f985800a755099a173f95d62988789110bba0f57efa9dd92bbba03c` |
| `vm-console-dark.png` | `f4aca6b464bdd2d35689cace6fffd1262f4b0773ee3627ed231643a30f47fcea` |
| `social-preview.png` | `0761b44bc5782410d6cdd33a0d9811c9cce086c20bdbd9e8cc38f0e2b14c4331` |
| `chv-wordmark.svg` | `7b198eabed2ffc6e420aae0969000ad8305f356634b31690789e3970ddcd8239` |
| `architecture-diagram.svg` | `34eceaac0948c1caeaaf94a18b9718864eb8eb2ef7cdc49a196497dc64548bf5` |

Regenerating an image changes its hash. Update this table in the same change.

## Social preview card

`social-preview.png` is a 1280×640 composition, not a separate product capture.
It embeds `chv-wordmark.svg` and the real `dashboard-dark.png` from this
directory — the same 2026-12-04T12:00:00Z capture produced by
`CHV_SOURCE_DB=/var/lib/chv/controlplane.db CHV_CAPTURE_NOW=2026-12-04T12:00:00Z scripts/screenshots/run.sh --publish`
(see the Capture record above). The card adds
only the product line and the truthful scope line "Technical Preview · Single
host · Apache-2.0"; it adds no UI, metrics, hosts, or release claims.

Regenerate it with:

```bash
node scripts/screenshots/social-preview.mjs
```

The card is deterministic on the same host and font set; another host can differ
in text rasterization. See
[`scripts/screenshots/README.md`](../../../scripts/screenshots/README.md) for the
command and the manual GitHub upload step.

## Sanitization checks

- No real usernames, email addresses, API tokens, certificates, customer names,
  or public IP addresses are visible. NIC addresses are rewritten to
  `192.0.2.0/24` and locally-administered `02:00:00:…` MACs.
- Network observed state is absent on purpose. #794 records that the current
  control plane does not report it yet, so the demo does not fabricate a healthy
  network row.
- The disposable database, config, logs, and session data stay under the
  work directory and are not committed. The work directory is removed on exit
  unless `CHV_CAPTURE_KEEP=1`.
- The capture user exists only in the disposable copy and uses a per-run
  generated password. The JWT secret is the local agent secret when readable,
  otherwise a per-run random value.
- The UI copy shown in the images ("Serial Console", the Architecture Designer
  subtitle) is the copy in this change; the images were regenerated from that
  build.

## Refreshing these images

Run the harness twice with the same `CHV_CAPTURE_NOW`, compare file names,
dimensions, and content, then publish with `--publish`. Update this file and the
committed hashes in the same change. The full procedure is in
[`scripts/screenshots/README.md`](../../../scripts/screenshots/README.md).

# W2/W3 live qualification preparation, runbooks, and Phase 4 decision brief (2026-12-30)

**Status:** preparation and planning document only. This is a non-lab,
documentation-only slice: it changes no production code, proto/generated Rust,
migration, capability token, advertisement, default-off gate, qualification
claim, approval, enablement, issue closure, pin, release status, or release
tag. No live KVM/lab/qualification command was run for this document, and no
row below is a qualification result. All execution steps are prep work to be
run later under an exclusive lab slot and the claim gates in the
[claim approval and qualification plan](2026-12-30-claim-approval-and-qualification-plan.md).

**Baseline:** `origin/main@53b1fa23` (implementation work for `#1350` merged in
PR `#1371`; `#1348`/`#1345` relay implementation in PR `#1372`, plus `#1345`
CSP/nginx-scope/browser-smoke fixes in PRs `#1356`/`#1361`; see the
[W2/W3 gap-closure plan](2026-12-30-gap-closure-and-implementation-progress-plan.md)).
Release truth is unchanged: stable `v0.3.0`, candidate `v0.4.0-rc.23`,
`qualified: false`; multi-host remains `[CODE-SUPPORTED, UNQUALIFIED]` (see
[`docs/release/status.yaml`](../release/status.yaml)).

**Authoritative inputs:** the
[#1350 node enrollment plan](2026-12-29-webui-node-enrollment-plan.md), the
[#1348 console transport safety analysis](2026-12-29-1348-console-transport-safety-analysis.md),
[ADR-029](../specs/adr/029-multi-host-dispatch.md) §6.1–§6.2, the
[cluster API contract](../specs/contracts/chv-cluster-api-v1.md), the
[WebUI API/BFF spec](../specs/spec/webui-api-bff-spec.md),
[`docs/DEPLOYMENT.md`](../DEPLOYMENT.md),
[`docs/OPERATIONS.md`](../OPERATIONS.md), the
[multi-host PKI runbook](../runbooks/multi-host-pki.md),
[`docs/install/upgrade.md`](../install/upgrade.md), and
[`CONTRIBUTING.md`](../../CONTRIBUTING.md).

## 1. Scope, non-claims, and immutable guardrails

### 1.1 What this document provides

1. A shared evidence, host-guard, secret-scan, and stop-condition contract for
   W2 and W3 live qualification.
2. An executable W2 (`#1350`) two-node fresh-host live runbook covering both
   the WebUI one-time bundle flow and the CLI one-liner/token-only CSR flow,
   lifecycle/refusal matrices, quotas/rates/concurrency, zero-interruption
   checks, upgrade/packaging, secret/no-`jwt.secret` scans, and preserved
   failures.
3. An executable W3 (`#1348`/`#1345`) console/boot-log live runbook covering
   single-host UDS and multi-host mTLS on both direct control-plane
   `[http_tls]` and installed-edge paths, ticket/authz/key rotation/revocation
   matrices, compatibility/limits/drain/backpressure, no-`:8444`/no-new-port
   exposure proof, nginx-free proof or limitation disposition, and
   secret/log/metrics scans.
4. A Phase 4 decision brief listing concrete open decisions and required
   tests/threat model without inventing approved choices.

### 1.2 Explicit non-claims

- This document does **not** qualify `#1350`, `#1348`, or `#1345`, does not
  approve any claim, and does not change any capability advertisement,
  capability token, default-off gate, support-matrix row, or release status.
- Online node enrollment is code-supported only; no real-host/two-node/nested-KVM
  live qualification evidence has been captured on this baseline.
- The managed console/boot-log relay is `[CODE-SUPPORTED, UNQUALIFIED]`; it
  remains default-off. Default installers do **not** provision console ticket
  signing keys, and missing keys fail closed with typed
  `503 CONSOLE_ROUTE_UNAVAILABLE`. Legacy direct mode
  (`console_legacy_direct_enabled = true`, `agent_ws_address`,
  `?proxied=false`, nginx `$ws_backend`/`chv-console-backends.conf`) remains
  default-off and is not to be enabled to make a test pass.
- Joined nodes enrolled through the online add-host/join-token paths start
  with `console_enabled = false`, omit `jwt.secret`, and must not materialize
  `/etc/chv/jwt.secret` or `/etc/chv/jwt_secret`. Their console remains
  explicitly unavailable until Phase 4 per-node console trust is implemented
  and qualified.
- Multi-host operation remains `[CODE-SUPPORTED, UNQUALIFIED]`. No live
  qualification run may transfer evidence to another commit, tag, candidate,
  or release.
- Passing automated tests (`cargo nextest`, package checks, browser smoke) is
  pre-work, not live qualification evidence.

### 1.3 Hard boundaries (any violation is a stop condition)

- No `--seccomp false`, `log`, or `errno` qualification, no plaintext
  migration/console fallback, and no boundary weakening to make a pass.
- No `:8444` exposure, no non-loopback `console_bind`, no new node port, and no
  nginx per-node `IP:8444` map entries.
- No `jwt.secret` distribution to joined nodes, no CP-minted node private keys
  on the token-only path, no shared HS256 fallback when a hardened console
  verification key is configured, and no cross-node secret/config transfer.
- No legacy `/internal/bootstrap-token` use through the WebUI or any edge;
  nginx must continue to return `404` for `/internal/`.
- No offline SQLite writes against a running control plane; upgrade steps use
  the documented planned CP stop/restart, never a per-add-host restart.
- No edited historical migrations or fixtures; no migration/version shortcut.
- No writing qualification results into this prep document; results belong in
  a new evidence document under `docs/evidence/` only after the run and
  independent review.

## 2. Shared execution contract (W2 and W3)

### 2.1 Topology and exclusive lab ownership

- Use only an exclusive nested-KVM lab slot with explicit `/dev/kvm` and
  deployment-root coordination. Do not run W2 and W3 live legs concurrently
  unless the slot explicitly assigns separate hosts/roots.
- W2 two-node boundary:
  - **node1**: pre-existing CHV deployment under test (control-plane authority
    plus compute services and at least one running VM with a continuous
    console/boot-log path) to prove zero-interruption and no-rewrite during an
    add-host.
  - **node2**: fresh host that passes the installer's fresh-host preflight
    (no active CHV services, no CHV runtime processes, no CHV config/PKI/
    identity/DB/workload state, no unit files or binaries). Revert node2 to a
    clean snapshot (or fully decommission and wipe it) between independent
    join legs; never reuse a partially joined node.
  - Concurrency/multi-use legs that require more than one simultaneously fresh
    node must use disposable fresh lab clones (`node2a`/`node2b`) with distinct
    management IPs. If the window has only two hosts, record those rows as
    **not executed (host-limited)** rather than relaxing the fresh-host rule.
- W3 uses the same exclusive boundary:
  - single-host path: all-in-one deployment on one node, exercising UDS
    (`NodeClientPool`/single-host transport) through both direct CP
    `[http_tls]` and the installed-edge (`nginx`) path.
  - multi-host path: control-plane host plus enrolled compute node(s) over
    mTLS `:9443`; a second compute node is useful for cross-node ticket
    rejection but the core matrix can start with CP + one compute node.
  - A single-host and multi-host run may share the lab host set only serially;
    do not overlap.

### 2.2 Run identity, artifact naming, and preserved failures

- Every live run gets a UTC run id:
  `qual-<w2|w3>-<YYYYMMDDTHHMMSSZ>-<short-sha>`.
- Raw artifacts live outside the repository under
  `/tmp/opencode/qual-<lane>-<run-id>/` (or the lab-assigned root), with a
  root-only top-level directory and a top-level `SHA256SUMS` covering every
  payload file and manifest.
- Record in `manifest.json` / `manifest.txt` before any leg:
  exact commit and tree (`git rev-parse HEAD`, `git write-tree`, clean
  `git status --porcelain`), branch, candidate version, host/kernel
  (`uname -a`, `lsb_release -a`), `/dev/kvm` identity/perms, and tool versions.
- Record every built/downloaded artifact and sha256:
  tarball, `.deb`/`.rpm` files, `chv-controlplane`, `chv-agent`, `chv-stord`,
  `chv-nwd`, `chvctl`, `chv-node-join`, installer script, and UI tree hash.
- Name attempts `attempt-01-<UTC>-<label>/`, `attempt-02-...`; never overwrite
  or edit an attempt directory. A failed attempt stays in place with its raw
  logs and final classification; a later passing attempt does not delete or
  patch earlier failures. Re-runs start a new attempt directory (or new run id
  when candidate/commit changes).
- Each attempt records commands (argv), start/end UTC, durations, pass/fail
  totals, markers, service logs, DB/artifact hashes, and exact refusal
  codes/messages.
- After the run, compute `sha256sum -c SHA256SUMS` and record archive
  provenance (location, size, manifest hash). Raw artifacts remain lab-only
  until promoted by the evidence package process.

### 2.3 Host guard, zero-interruption capture, and evidence manifest

Before and after each attempt capture on every lab host:

```bash
# Host identity and KVM
uname -a; cat /etc/os-release; ls -l /dev/kvm; stat /dev/kvm

# Existing CHV/edge service state (PID, start time, restarts, active state)
systemctl show -p Id -p ActiveState -p SubState -p MainPID \
  -p ExecMainStartTimestamp -p NRestarts \
  chv-controlplane chv-agent chv-stord chv-nwd nginx 2>&1

# Process table and listeners
ps -eo pid,lstart,cmd | grep -E '(chv-|nginx|cloud-hypervisor)'
ss -ltnup

# Config/PKI/edge snapshots with hashes and mtimes
find /etc/chv /etc/nginx -maxdepth 4 -type f -print0 2>/dev/null \
  | sort -z | xargs -0 sha256sum
find /etc/chv /etc/nginx -maxdepth 4 -type f -printf '%p %U:%G %m %TY-%Tm-%TdT%TH:%TM:%TS\n' 2>/dev/null

# Data tree presence/modes (avoid dumping secret contents into evidence)
find /var/lib/chv -maxdepth 3 -printf '%p %U:%G %m %s\n' 2>/dev/null | sort
```

- Save baseline/after pairs and diff them. Host-guard expected changes must be
  named explicitly in the attempt record (for example node2 package/config
  creation during its own join, or the planned CP stop/restart during an
  upgrade leg). Everything else is a mismatch and a stop condition.
- Do not copy secret file contents (`jwt.secret`, private keys, tokens,
  passwords) into evidence; record only existence, ownership, mode, and
  sha256 when needed for change detection. For secret scans, record matched
  path/pattern counts, never the matched secret value.

### 2.4 Secret handling and mandatory scans

- Tokens, join bundles, private keys, passwords, and ticket values are
  root-only (`0600`/`0640` per contract), never in command lines visible to
  other users, never in URLs, and never in evidence text.
- Scan every captured log, audit export, DB export, HTTP error body, metric
  scrape, and artifact text for:
  - join-token prefix `chv_jtok_`, bundle token material, and the one-time
    token value supplied to the installer (compare by scanning with a value
    read from the secret file in-process, writing only hit counts);
  - PEM headers indicating private keys (`BEGIN .*PRIVATE KEY`) outside the
    expected node-local root-only key files;
  - the control-plane `jwt.secret` value outside node1's expected root-only
    config file;
  - console tickets (JWT-shaped strings) in URLs, access logs, proxy logs,
    stderr, audit metadata, or metric labels.
- Record the scan command, pattern list, file count, and zero/non-zero hit
  counts in the attempt directory. Any hit in an output/evidence surface is a
  stop condition.

### 2.5 Common stop conditions

Stop the leg immediately, preserve artifacts, and do not retry over the
failure when any of the following occurs:

- any secret/token/private key/`jwt.secret` content or console ticket appears
  in logs, URLs, audit, metrics, errors, DB exports, or evidence;
- an unexpected existing-service PID/start-time/restart delta, config/PKI/
  nginx/cert rewrite, or in-flight VM/console interruption occurs during
  add-host (outside a separately planned upgrade restart window);
- a joined node contains `/etc/chv/jwt.secret` or `/etc/chv/jwt_secret`, or
  receives the fleet `jwt.secret` value;
- `:8444` is bound non-loopback or reachable from another host/segment, a new
  node port appears, or legacy direct mode is enabled to rescue a failure;
- a replay/expired/wrong-node/cross-node/audience-mismatched token or ticket
  is accepted, or a refusal is bypassed by fallback;
- the control plane runs unplanned offline SQLite writes, migrations fail or
  apply twice, or a legacy `/internal/bootstrap-token` request reaches the
  handler through the edge;
- host guard differs beyond the declared expected changes, or concurrent lab
  work contaminates `/dev/kvm`/network/state;
- test code/harness is patched to turn a failure into a pass, or a boundary is
  weakened.

## 3. W2 — `#1350` online enrollment live qualification runbook

### 3.1 Candidate, build, and package artifacts

Pre-work on the qualification candidate (not a substitute for live evidence):

```bash
git rev-parse HEAD; git write-tree; git status --porcelain
cargo build --release --workspace --locked
make build-release                 # tarball under dist/
make package-deb                   # .deb under dist/packages
make package-rpm                   # .rpm under dist/packages
make package-check
make package-safety
make package-smoke-deb
make package-smoke-rpm
make package-smoke-webui
```

- Record hashes of all binaries/tarballs/packages and the installer/helper.
- Confirm the candidate includes `chv-node-join` in the tarball/packages, the
  installer join modes (`--join-bundle`, `--join-token-env|--join-token-file|--join-token-stdin`,
  `--ca-fingerprint`), and control-plane migration
  `0117_node_enrollment_invitations.sql`.
- `scripts/quick-install.sh` is an existing single-host installer/upgrader; it
  does **not** accept the join-bundle/join-token flags. Cover it as the
  pre-existing/upgrade host path, not as an online-join entry point.

### 3.2 Baseline and control-plane prerequisites

1. Prepare node1 with a candidate deployment (all-in-one or documented
   control-plane+agent shape for the ledger) that includes:
   - a running in-flight VM with a continuous guest/serial heartbeat marker;
   - `[node_enrollment]` configured with `public_url`,
     `installer_base_url` (the HTTPS edge serving `/install-node.sh` and
     `/install-node.sh.sha256`), `cp_server_ca_cert_path`, and
     `cp_client_ca_cert_path`; node CA from `[tls].ca_cert_path`;
   - a working admin login and a password-changed admin account (the
     `must_change_password` refusal is also a separate matrix row);
   - optionally a legacy unmarked certificate node if the compatibility window
     is in scope for this run.
2. Confirm `GET /v1/nodes/enrollment-capabilities` reports `available: true`
   with TTL/use/capability limits and the CP CA fingerprint; if unavailable,
   record the reason code and stop the online join leg (do not patch config
   mid-run without recording a new attempt).
3. Capture host guard baseline on node1 and node2. Confirm `0117` is already
   applied on node1 before any add-host leg; adding a host must not require a
   CP restart or migration.
4. Start continuous probes on node1 for the entire add-host window:
   - HTTPS `/health` and `/ready` (plus authenticated API version) every 1–2 s;
   - in-flight VM state (`vm get`/API) and guest heartbeat/serial marker;
   - existing console/boot-log probe on the current path;
   - record probe start/end, sleep cadence, failures/timeouts, and timestamps.
5. Prepare node2 as a clean fresh-host snapshot. Optionally run the
   fresh-host refusal check first:
   - create a sentinel existing CHV config/unit/state on a disposable snapshot
     (or start a dummy CHV service), run the join command, assert refusal
     ("node join requires a fresh host" family) with zero package/config/
     service/network side effects, then remove the sentinel and restore the
     clean snapshot before the actual join.

### 3.3 Protocol A — WebUI Add-host one-time bundle on fresh node2

1. As admin in the WebUI at `/nodes`, select **Add host**, enter strict
   `node_id`, canonical unicast `expected_advertise_addr`, optional display
   name, and issue the invitation. Do not auto-issue by opening the modal.
2. Inspect the browser/API behavior for:
   - `POST /v1/nodes/enrollment-invitations` returns the one-time
     `chv-join-<node-id>.chvjoin` bundle (strict versioned JSON), invite
     metadata, expiry countdown, and CP CA fingerprint;
   - every response, success and error, carries `Cache-Control: no-store, max-age=0`,
     `Pragma: no-cache`, `X-Content-Type-Options: nosniff`;
   - bundle/secret is not rendered into URL, localStorage, sessionStorage,
     console, toasts, or analytics, and is discarded on modal close/route
     change/logout; object URL revoked;
   - bundle saved root-only (`0600`) and deleted after join.
3. Inspect the bundle offline (on node1/root, not in evidence):
   - contains only bootstrap-class cert/key, one-time token, public CP/node
     trust anchors, CP URL, expected advertise address, node id;
   - bootstrap cert has OU `chv-cert-class=bootstrap`, `clientAuth` EKU,
     short TTL bound to invitation expiry, CN/DNS SAN matching the node id;
   - no `jwt.secret`, no CA private keys, no long-lived node identity private
     keys, no CP-held node key outside the bootstrap credential.
4. On fresh node2, run the printed command with the bundle path:
   ```bash
   sudo ./install.sh --role=node --join-bundle /root/chv-join-<node-id>.chvjoin
   ```
   (use `./scripts/install.sh` from a repository checkout). Confirm:
   - fresh-host preflight and bundle/helper validation occur before any
     package/config/network/service mutation;
   - `chv-node-join bundle` stages root-only inputs; helper prints no secrets;
   - only compute-node packages/services start (`chv-stord`, `chv-nwd`,
     `chv-agent`); no control-plane service is started on node2;
   - node reaches enrolled/healthy state (`TenantReady` or the run's documented
     ready state) and advertises the expected management endpoint/version.
5. Verify post-join node2 posture:
   - managed node certificate carries OU `chv-cert-class=managed`; bootstrap
     serial/token are retired in the CP DB with an audit row; retry using the
     same bundle/token fails with typed refusal (see matrix) and leaves no
     orphan node/credential;
   - `/etc/chv/jwt.secret` and `/etc/chv/jwt_secret` do **not** exist; the
     fleet `jwt.secret` value does not appear anywhere on node2;
   - `console_enabled = false`, `console_bind` remains `127.0.0.1:8444` if
     present, and the agent does not start the legacy console listener with a
     shared-secret fallback; joined-node console is unavailable (documented,
     not a failure to “fix” in W2);
   - no new node port/listener beyond the documented agent mTLS `:9443` and
     existing service ports.
6. Record node1 host-guard after, probe continuity, in-flight VM/console
   continuity, and audit rows (`node.enrollment_invitation_create`, enrollment
   commit, no secret in audit). Delete the bundle from node1 and node2.

### 3.4 Protocol B — CLI one-liner and token-only CSR on fresh node2

1. From an authenticated admin `chvctl` context:
   ```bash
   chvctl --server https://<cp-edge>/ node join-token create \
     --label <label> --ttl 30m --max-uses 1 [--intended-node-id <node-id>]
   chvctl --server https://<cp-edge>/ node join-token list
   chvctl --server https://<cp-edge>/ node join-token revoke --token-id <id> [--reason <reason>]
   ```
   Record only `token_id`, label, TTL/expiry, max/use counts, intended node,
   `ca_fingerprint_sha256`, and the one-liner shape; never store the printed
   `chv_jtok_…` token or the full one-liner with token material in evidence.
2. Verify the created token is shown once, stored only as SHA-256 at rest, has
   TTL bounds 300–3600 s (default 1800 s), `max_uses` 1–1000, optional node
   binding, and audit action `node.join_token_create`; list/revoke/absent or
   revoked tokens follow the matrix. `list` must never include token material.
3. Execute the printed prompt-only one-liner on fresh node2 (token entered via
   `read -rsp`, advertise IP entered interactively, no token in shell history
   or argv). It must:
   ```text
   curl -fsSL --proto '=https' --tlsv1.2 <installer_base_url>/install-node.sh -o /tmp/chv-install-node.sh
   (cd /tmp && curl -fsSL --proto '=https' --tlsv1.2 <installer_base_url>/install-node.sh.sha256 | sha256sum -c -)
   sudo --preserve-env=CHV_JOIN_TOKEN bash /tmp/chv-install-node.sh \
     --role=node --join-token-env CHV_JOIN_TOKEN \
     --control-plane-url <cp> --ca-fingerprint <fp> \
     --node-id <node-id> --advertise-addr "$CHV_ADVERTISE_ADDR"
   ```
   Confirm checksum verification fails closed on a deliberately mismatched
   checksum (test on a disposable attempt or by verifying local file with
   expected mismatch handling) while the real leg passes over HTTPS with the
   pinned CA fingerprint; wrong CA fingerprint must fail before host mutation.
4. Confirm `chv-node-join token`:
   - discovers CP trust via pinned CA fingerprint, calls public
     `GetEnrollmentTrust` then token-only `JoinNode` with locally generated
     CSRs;
   - CP never receives or stores node private keys: verify node-generated
     private keys exist only in node-local root-only identity material and
     no corresponding private key PEM appears in CP filesystem/DB/artifacts;
   - stages the managed identity generation and starts only node services like
     Protocol A.
5. Verify post-join node2 posture and node1 zero-interruption exactly as in
   Protocol A steps 5–6, including `console_enabled = false`, no
   `jwt.secret`, no legacy console listener, and audit rows
   `node.join_token_create` / enrollment commit with no secret content.

### 3.5 Invitation/token lifecycle and refusal matrix

Run each row on a fresh attempt/node (or a fresh snapshot) and record the HTTP
status, exact typed `code`, message class, whether any token/use/cert was
consumed, and resulting DB/audit state. Do not assert only on UI text.

| Case | Trigger | Expected behavior (verify exact code/message) | State/evidence assertions |
|---|---|---|---|
| Availability unconfigured | Launch CP without complete `[node_enrollment]` trust/config | Capabilities report unavailable / creation refused `NODE_ENROLLMENT_UNAVAILABLE` | No token/invitation/cert persisted; no migration/restart |
| Credential/CA unavailable | Remove/break credential encryption or CA path on a disposable CP config | Refusal `NODE_ENROLLMENT_CREDENTIALS_UNAVAILABLE` / `NODE_ENROLLMENT_UNAVAILABLE` | Fail closed before issuance; no orphan row |
| TTL bounds | Create invitation/token with 299 s and 3601 s (and default/min/max values) | Out-of-range refused `NODE_ENROLLMENT_TTL_INVALID`; 300/1800/3600 accepted | No row created on refusal; accepted expiry matches UTC |
| Max uses bounds | `max_uses` 0 and 1001 via CLI/API | Rejected (CLI/API validation; typed invalid argument) | No token row created |
| Invalid id/advertise | Invalid node id; loopback/unspecified/multicast advertise; missing advertise | `NODE_ENROLLMENT_ID_INVALID`; `NODE_ENROLLMENT_ADVERTISE_ADDR_INVALID` / `_REQUIRED` | Nothing staged/consumed |
| Pending duplicate | Create second pending invitation for same node id | `NODE_ENROLLMENT_PENDING_EXISTS` | First invitation unchanged/usable |
| Pending limit | Create pending invitations up to store cap (100 pending) on disposable DB/config | 101st refused `NODE_ENROLLMENT_PENDING_LIMIT` | Existing pending rows unaffected; clean up |
| Existing active node | Create invitation/token intended for an already enrolled node id | `NODE_ENROLLMENT_NODE_EXISTS` | Existing node/credential untouched |
| Tombstoned node | Remove/tombstone a node, then attempt re-enroll/invitation/token for its id | `NODE_ENROLLMENT_TOMBSTONED` | No new node row; old state remains tombstoned |
| Wrong node binding | Token with `--intended-node-id <A>` used with node id `<B>` (or bundle for B) | `ENROLLMENT_TOKEN_NODE_MISMATCH` | Token use not consumed; no cert issued; correct node remains able to use token if still valid |
| Advertise mismatch | Bundle/token advertise IP differs from invitation expected advertise (or wrong IP) | `NODE_ENROLLMENT_ADVERTISE_MISMATCH` | Nothing enrolled/consumed; no orphan cert |
| Unknown/expired/revoked/exhausted token | Unknown `chv_jtok_…`; TTL-expired token (min 300 s timed leg); revoked token; use count exhausted | `ENROLLMENT_TOKEN_INVALID` | No cert/node consumed; audit/denial records safe metadata only |
| Invitation cancel | Create invitation, cancel before join, then try bundle/token | Cancel succeeds; subsequent join refused with typed retired/invalid refusal (`ENROLLMENT_BOOTSTRAP_CERT_RETIRED` and/or `ENROLLMENT_TOKEN_INVALID` per observed path) | Bootstrap serial + token retired synchronously; no node row/cert; audit `node.enrollment_invitation_cancel` |
| Invitation expiry | Create 300 s invitation and wait past expiry | Status becomes expired; join refused typed retired/invalid | Serial/token unusable; no node row/cert |
| Replay consumed invitation/token | Reuse consumed bundle/token or replay consumed bootstrap credential | `ENROLLMENT_TOKEN_REUSED` / `ENROLLMENT_BOOTSTRAP_CERT_RETIRED` (bootstrap serial retired even with later valid token) | Fail closed; no second enrollment; no token re-burn/collateral denial of live managed cert |
| Bootstrap cert class misuse | Use bootstrap-class cert for steady-state/rotation RPCs; use managed cert for `EnrollNode`/token-only join | `ENROLLMENT_CERT_CLASS_INVALID` | Steady-state/rotation refused; managed cert cannot bootstrap; no cert issued |
| Retired bootstrap cert | Try old bootstrap cert after enrollment/cancel | `ENROLLMENT_BOOTSTRAP_CERT_RETIRED` | Even if a later valid token exists, old serial rejected; valid managed node unaffected |
| Legacy unmarked cert policy | Unmarked cert with `CHV_STRICT_NODE_CERT_CLASS` unset vs set to `1` | Unset: compatibility window accepted (documented legacy behavior); set: `ENROLLMENT_CERT_CLASS_INVALID` | Record exact behavior for Phase 4 compatibility decision; no collateral denial of managed certs |
| Concurrent invitation enroll/cancel | Start bundle enroll and cancel the same invitation concurrently on fresh node | Exactly one winner; loser typed refusal | No orphan credential/node; no usable bootstrap material remains; DB/audit atomic |
| Concurrent token race | Two fresh-node/two-helper token joins race a `max_uses=1` token | Exactly one succeeds; loser typed invalid/reused refusal | One node/credential; use_count=1; no orphan cert; live node unaffected |
| Reusable token max uses | `max_uses=2` across two distinct fresh nodes (requires two fresh clones) | First two succeed; third refused | `use_count` accurate; revocation only affects future joins |
| Revoke token | Enroll one node, revoke token, try future join | Revoke succeeds (`node.join_token_revoke`); future join refused `ENROLLMENT_TOKEN_INVALID` | Already enrolled node unaffected |
| Admin authz/CSRF/password | Non-admin create/cancel/revoke; POST without CSRF; admin with `must_change_password=1` | `403 FORBIDDEN`; `CSRF_REJECTED`; `PASSWORD_CHANGE_REQUIRED` | No mutation/row/audit success |
| Admin mutation rate limit | >30 admin mutations/min by same actor | Excess refused `NODE_ENROLLMENT_RATE_LIMITED` | No row created for refused calls; existing state safe |
| Enrollment attempt rate limit | >60 enrollment attempts/min from same source IP | Excess refused `ENROLLMENT_RATE_LIMITED` | No cert/token burn from rate-limited calls; source-scoped |
| No-store on errors | Trigger each error shape and inspect headers | `Cache-Control: no-store, max-age=0`, `Pragma: no-cache`, `X-Content-Type-Options: nosniff` on every response | One-time bundle/token never cached by browser/intermediary |
| Fresh-host refusal | Run join on node with active CHV service/process or CHV config/PKI/identity/DB/workload/unit/binary state | Installer refuses fresh-host requirement before any download/install/config/service/network change | Host guard before/after identical; no partial staging left |
| Edge/internal isolation | `curl` `/internal/bootstrap-token` through installed edge, and try WebUI/one-liner access | `404` at edge (or loopback-only handler refusal locally); not used by WebUI enrollment | nginx config blocks `/internal/`; no proxied reachability |

For timed expiry legs, record exact create/expiry timestamps and wait at least
the TTL plus clock-skew margin without changing host clocks. Do not make
offline SQLite edits to fast-forward expiry.

### 3.6 Quota, rate, and concurrency execution notes

- Quota rows (pending cap 100, TTL/use bounds) may use a disposable CP database
  snapshot/restart only on a non-evidence fixture leg; the evidence CP must
  stay under normal `systemctl` lifecycle. Never edit the live evidence DB.
- Rate-limit rows must distinguish admin mutation limiter (30/min/actor) from
  enrollment attempt limiter (60/min/source IP); capture the response code,
  `Retry-After` if present, and confirm a different actor/source is unaffected.
- Concurrency rows require synchronized start and independent staging dirs;
  capture both processes' outputs, DB state, audit rows, and absence of
  orphan certificates. If the two-host window cannot supply two fresh compute
  clones for `max_uses=2`, record that row as not executed and keep the
  limitation visible in the evidence doc.

### 3.7 Zero-interruption and no-rewrite invariant checks

During and after each add-host leg (Protocols A and B), verify on node1:

- `MainPID`, `ExecMainStartTimestamp`, and `NRestarts` for
  `chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd`, and `nginx` are
  unchanged from baseline; no service restart/reload occurred.
- continuous probes show zero failed/timed-out samples (or record any
  transient with exact timestamp and classify); in-flight VM stayed Running
  with guest heartbeat continuity and unchanged VMM PID/start time; existing
  console/boot-log probe stayed usable.
- `/etc/chv/controlplane.toml`, `/etc/chv/agent.toml`, `/etc/nginx` files,
  and certs are byte-identical (no config/cert/nginx rewrite); control-plane
  DB is the only expected mutable state, written by the running service (no
  offline sqlite3 write, no WAL ownership surprise).
- No new CP migration or CP restart was needed for add-host; migration `0117`
  was applied only during the planned upgrade leg (or was already present).
- Node2's join performed no write/rewrite on node1 and did not receive node1
  config/PKI/keys/`jwt.secret`.

### 3.8 Upgrade, packaging, and compatibility checks

1. **Pre-`0117` upgrade leg.** Deploy the pre-`0117` baseline (for example
   `v0.4.0-rc.23`, which has no `0117_node_enrollment_invitations.sql`;
   verify migration head before starting) with an existing node and workload
   state. Back up `/etc/chv` and `/var/lib/chv` per
   [`docs/install/upgrade.md`](../install/upgrade.md). Upgrade to the candidate
   using the documented package/installer path with the **planned** CP stop,
   install, CP start, and node daemon/agent/nginx restart order; record this
   window separately from add-host zero-interruption. Verify:
   - migrations apply once and include `0117` (and whatever candidate head is
     expected); startup healthy; pre-upgrade rows/certs/nodes preserved;
   - legacy nullable `bootstrap_tokens` rows and legacy scripts remain
     compatible per the documented compatibility window (do not use the
     legacy path for the main WebUI/CLI join legs);
   - after upgrade, both online join protocols work without any further CP
     restart.
2. **Packaging coverage.** Separate fresh-node attempts for tarball,
   `.deb`, and `.rpm` (on matching OS families/containers as available) using
   the join-bundle and token one-liner flows where package/helper layout
   supports them; record exact package versions/hashes and service layout.
   Run `make package-check`, `make package-safety`, `make package-smoke-deb`,
   `make package-smoke-rpm`, and `make package-smoke-webui` as supporting
   automated/container checks (not live KVM qualification). Record
   `scripts/install.sh` legacy/manual node install compatibility and
   `quick-install.sh` existing-host upgrade behavior; do not claim
   quick-install supports join flags.
3. **Compatibility/refusal checks.** Verify old control plane without `0117`
   refuses/handles enrollment routes safely after upgrade sequencing (do not
   run an unsupported new-node-against-old-CP combination as a pass), and new
   CP with legacy bootstrap token/script works only as explicitly documented.
   Check fabricated/truncated bundle files, wrong bundle version/schema,
   symlink/permission surprises, and missing helper fail closed before host
   mutation.

### 3.9 Secret and no-`jwt.secret` scans

For every W2 attempt, run and record:

```bash
# Existence/mode check on joined node (expected: absent)
ls -l /etc/chv/jwt.secret /etc/chv/jwt_secret 2>&1 || true
# Fleet secret value leakage scan (read value in-process; record counts only)
# Scan /etc/chv, /var/lib/chv, /tmp/chv-*, /var/log, journal since leg start,
# CP audit export, DB text dump/strings, and all evidence files for:
#   - actual CP jwt.secret value
#   - "chv_jtok_" token material and bundle one-time token value
#   - "BEGIN .*PRIVATE KEY" outside expected node2 root-only key files
#   - token/private-key values in command lines/process args
```

- Confirm the WebUI bundle is not present in browser caches/storage, download
  directory remnants beyond the explicit 0600 file, shell history, or logs;
  confirm node2 bootstrap credential/token are deleted after enrollment and
  the retired serial is refused.
- Confirm audit rows (`node.enrollment_invitation_create`,
  `node.enrollment_invitation_cancel`, `node.join_token_create`,
  `node.join_token_revoke`, enrollment commit/denial events) contain no
  token/private-key/PEM/secret values; `join_bundle` response is not logged by
  the BFF/CP.
- Confirm CP database stores invitation/token hashes and public cert metadata
  only; private node keys exist only on node2 for the token-only path, and
  only the short-lived bootstrap key exists for the Option B bundle flow.

### 3.10 W2 pass criteria and preserved-failure rules

A W2 evidence package is ready for review only when:

- candidate/capture identity and host guard are complete, all attempts
  preserved, and all stopped/failed rows classified (product defect vs harness
  vs host-limited vs documented limitation);
- both WebUI bundle and CLI token one-liner flows reach enrolled/healthy node
  state on fresh hosts, with all refusal/lifecycle/rate/concurrency rows
  executed or explicitly dispositioned as host-limited;
- zero-interruption evidence proves node1 service PIDs/start times/`NRestarts`,
  continuous probes, in-flight VM/console continuity, and no config/nginx/cert
  rewrite; no CP restart/migration per add-host;
- upgrade/package evidence from pre-`0117` is captured, and secret/
  no-`jwt.secret`/cert-class/no-new-port scans are clean;
- no claim is made, no gate enabled, and multi-host remains unqualified.

Preserved-failure rule: do not delete, rewrite, or “clean up” a failed attempt
to make the summary pass. Record root cause, whether a code/harness fix was
needed, and the new attempt/commit used for any rerun. A code fix requires a
new candidate identity and a fresh full evidence run; evidence never transfers
between commits.

## 4. W3 — `#1348` / `#1345` managed console and boot-log live runbook

### 4.1 Candidate, topology, and manual key provisioning

Pre-work: same clean build/package identity as W2, plus browser/CLI tooling
for the UI/WebSocket/boot-log checks. Confirm current config semantics:

- Control plane `/etc/chv/controlplane.toml`:
  - `console_legacy_direct_enabled` is top-level and `false` (default);
  - `[secrets] console_ticket_signing_key_path = "/etc/chv/console-ticket-signing.pem"`
    (PKCS#8 Ed25519 private key, CP-only, `root:chv 0640` or `chv:chv 0600`);
  - `[webui] enabled = true` with the candidate UI tree;
  - `[node_enrollment]` + existing management transport (`:9443` mTLS for
    multi-host or existing Unix socket for single-host).
- Every agent `/etc/chv/agent.toml`:
  - `[secrets] console_ticket_verify_key_path = "/etc/chv/console-ticket-verify.pem"`
    (SPKI public key only, `root:chv 0644`);
  - configured `node_id` matches enrolled id;
  - `console_bind = "127.0.0.1:8444"` (loopback only) and legacy
    `console_enabled`/shared-secret fallback is not used for the managed path.
- Keys are generated manually (installers do not provision them):
  ```bash
  sudo sh -c 'umask 077; openssl genpkey -algorithm Ed25519 \
    -out /etc/chv/console-ticket-signing.pem'
  sudo chown root:chv /etc/chv/console-ticket-signing.pem
  sudo chmod 0640 /etc/chv/console-ticket-signing.pem
  sudo openssl pkey -in /etc/chv/console-ticket-signing.pem -pubout \
    -out /etc/chv/console-ticket-verify.pem
  sudo chown root:chv /etc/chv/console-ticket-verify.pem
  sudo chmod 0644 /etc/chv/console-ticket-verify.pem
  ```
  Distribute only the public verification key to agents; never copy the
  signing private key to a node. Verify startup logs show
  `hardened console ticket signing configured` on CP and
  `console ticket verification configured` with `mode=ed25519` on each agent.
- Baseline paths to test:
  - **Direct CP `[http_tls]`**: binary serves HTTPS/WSS on `http_bind`
    (for example `0.0.0.0:443`) with `[http_tls]` cert/key,
    `CHV_COOKIE_SECURE=1`, no nginx in the path (and preferably no nginx
    installed or stopped/disabled); `/ws/vms/...` and `/v1/vms/console` are
    served by the binary listener.
  - **Installed edge**: `scripts/install.sh --role=control-plane` or
    installer-managed nginx TLS edge proxies `/` and `/ws/vms/...` unchanged
    to `127.0.0.1:8080`, rejects `/internal/` with `404`, and sets no
    static/CSP override.
- Create a test VM with a deterministic serial/boot-log marker and owner plus
  a second non-owner user for authz checks. Record VM id, node id, console
  marker, boot-log marker, and timestamps.

### 4.2 Single-host UDS protocol (direct CP and installed edge)

Run once on direct CP `[http_tls]` and once on installed edge:

1. Confirm no keys configured initially (fresh default install) →
   `POST /v1/vms/console` / console issue fails closed with typed
   `503 CONSOLE_ROUTE_UNAVAILABLE` (no `:8444` fallback, no legacy HS256).
2. Provision Ed25519 keys as §4.1, restart CP/agent, and confirm startup
   logs/config load. Confirm the node advertises `console.rpc-v1` and the
   single-host transport is the existing Unix socket.
3. Browser → BFF → agent UDS:
   - log in as VM owner in the UI, open the VM serial console; verify the
     browser connects same-origin `wss://<edge>/ws/vms/{node_id}/{vm_id}/console`
     (or direct CP origin), ticket travels only in the
     `Sec-WebSocket-Protocol` handshake header, never the URL;
   - verify interactive input/output and deterministic serial marker; check
     ticket `aud = chv:console`, subject `vm_id`, exact `node_id`, required
     `jti`, 60 s TTL + 5 s leeway;
   - verify `chvctl vm console <vm_id>` works through the same managed path
     and `chvctl` resolves the relative URL against the BFF base URL.
4. Boot-log read: UI and `chvctl vm boot-log <vm_id>` (`POST /v1/vms/console`,
   `aud = chv:console-log`) return a bounded tail when forced large. The
   gRPC/agent transport carries internal `truncated_bytes`/`truncated_lines`
   flags, but the current BFF response serializes only
   `{vm_id, content, lines}` (the UI type and `chvctl` consume that same
   shape); record BFF serialization of those flags as an implementation
   gap/follow-up rather than current live-run behavior. Verify interactive
   ticket rejected on boot-log and log ticket rejected on interactive attach.
5. Audit/metrics: confirm audit rows `console.issue`, `console.attach`,
   `console.close`, `console.boot_log_read` (actor, VM, node, bounded
   result/mode, non-credential `jti` only) and content-free metrics
   `chv_bff_console_operations_total`,
   `chv_bff_console_sessions_closed_total`,
   `chv_bff_console_frames_total`, `chv_bff_console_bytes_total`.
6. Record host guard and absence of any new listener/port/UDS unexpected
   endpoint; confirm no ticket in nginx/CP access logs, browser history, or
   errors.

### 4.3 Multi-host mTLS protocol

1. Use the control-plane host and one or more enrolled compute nodes with
   per-node credentials and mTLS `:9443` restricted to the
   control-plane/management network; no local agent required on CP-only host.
2. Configure CP signing key and agent verification keys as §4.1; restart both
   sides; confirm startup logs and `console.rpc-v1` advertisement.
3. Browser → BFF → `NodeClientPool` → agent mTLS:
   - install/browser at the managed edge opens console for a VM on each node;
     confirm BFF validates session/ownership, resolves live owner node,
     rejects path node mismatch, and mints node-bound ticket; browser never
     connects directly to agent;
   - confirm agent revalidates ticket claims and per-node credential identity
     and streams console bytes over existing gRPC;
   - verify boot-log on each node goes through the same `NodeClientPool` mTLS
     dispatch, not a CP-local file read; remove/unreachable node fails closed
     `503 CONSOLE_ROUTE_UNAVAILABLE`.
4. Capture `ss -ltnup`, nftables/iptables, and edge config on CP and nodes;
   confirm `:8444` is loopback-only/listening only on node's `127.0.0.1` (or
   absent for CP-only host), no new node port exists, and only existing
   management `:9443` is reachable from CP on node.
5. Repeat the core browser/boot-log/audit/metrics checks from §4.2 for the
   multi-host path. Record both direct CP `[http_tls]` (if multi-host CP can
   serve binary TLS in the lab shape) and installed-edge variants, or state
   exactly which topology was exercised and why.

### 4.4 Ticket/authz/key rotation/revocation matrix

| Case | Setup/action | Expected behavior (record exact HTTP/WS code) | Evidence |
|---|---|---|---|
| Missing/invalid CP or agent key | Start with absent/wrong-type (public at signer, private at verifier), malformed/unreadable key, or missing config | Process fails closed at startup or console issues `503 CONSOLE_ROUTE_UNAVAILABLE`; no legacy fallback | Config/startup logs; no listener change |
| Wrong key pair | CP signs with key A, agent verifies key B | Attach/boot-log refused typed `CONSOLE_TICKET_INVALID`/`CONSOLE_ROUTE_UNAVAILABLE`; no ticket accepted | Error code/audit; rollback to matching pair recovers |
| HS256/shared-secret rejection | Forge/legacy HS256 console JWT against configured Ed25519 verifier | Refused; verifier accepts only EdDSA when key configured; no symmetric fallback | Refusal code; config snapshot |
| Audience confusion | Interactive `chv:console` ticket on boot-log and `chv:console-log` ticket on attach | Refused typed invalid/refused; audiences domain-separated | Both directions captured |
| Subject/VM mismatch | Ticket for VM A presented for VM B / altered sub | Refused typed invalid/mismatch | Refusal; no VM B data |
| Node binding/cross-node | Ticket minted for node A used on node B, or path node id mismatched vs VM live node | Refused `CONSOLE_NODE_MISMATCH` / typed BFF mismatch; never routed/fallback to `:8444` | Both nodes' logs; path/claim mismatch |
| Expiry | Use ticket after TTL 60 s + 5 s leeway (timed) and just within leeway | Expired refused; within leeway valid until single-use/expiry rules; clock skew >5 s refuses | Timestamps, codes |
| Missing/invalid `jti` | Token lacking/duplicate `jti` or jti reuse | Mint/validate refuses required `jti`; reuse refused single-use | Validation/refusal |
| Replay | Reuse consumed interactive ticket; reuse consumed boot-log ticket; reuse a `jti` across audiences (consumed-ticket set is shared by `jti` across audiences) | `CONSOLE_TICKET_REPLAYED`/typed refusal; consumed set retained until expiry and keyed only by `jti` (no per-audience replay domains) | Replay refusal; consumed set bounded/fail-closed under pressure |
| Ticket not in URL/logs | Inspect browser/CLI URL, nginx/CP logs, errors, audit, metrics during valid and failed sessions | No ticket value or token in URL/history/logs/metrics/errors; only `jti` in audit if allowlisted | Grep/scan zero hits (counts only) |
| Non-owner/non-admin authz | Non-owner non-admin attaches/reads boot-log; owner attaches/reads; admin attaches/reads | Non-owner denied `403` (ownership runs first); owner/admin allowed per contract; absent/deleted VM returns `404` for admin/owner and `403` for non-owner | Status/code matrix |
| Path node mismatch / deleted VM | Request path node differs from live VM node; delete/move VM and retry | Typed refusal; no route to wrong node/local file | Refusal; audit/metrics |
| Old agent / missing capability | Drain/stop upgraded agent or use pre-`console.rpc-v1` agent binary | Typed `503 CONSOLE_ROUTE_UNAVAILABLE`; never falls back to `:8444` or legacy direct | Old-agent attempt; listener/firewall proof |
| Per-node credential revocation/rotation | Revoke node agent certificate/credential via CP admin path (and restart/rotate if applicable); attempt console | Dispatch refused authorized error/`CONSOLE_ROUTE_UNAVAILABLE`; no console stream; other live nodes unaffected | Revocation/rotation DB/audit; node logs |
| Signing key rotation (planned) | Follow `docs/OPERATIONS.md` rotation: new pair on CP + every agent, restart both sides; test mixed-key period and completion | New issues/attaches fail closed until both sides share pair; after all restart, console/boot-log works; tickets issued before rotation (60 s TTL) do not survive | Mixed-state refusals; post-cutover success; startup logs |
| Signing key rollback | Restore previous private/public pair on CP and all agents, restart | Console recovers on previous pair; no mixed-key mode; no legacy HS256 rollback | Rollback success; config/hash snapshots |
| Compromised CP key procedure | (Tabletop/drill on disposable pair) replace pair fleet-wide; confirm agents hold only public keys | Fleet-wide pair replacement works without node signing-key revocation; no node can mint accepted tickets | File presence/mode check; no private key on nodes |
| Legacy direct mode default-off | With `console_legacy_direct_enabled` unset/false, try `?proxied=false`, `agent_ws_address`, legacy nginx map | `503 CONSOLE_ROUTE_UNAVAILABLE`; nginx/managed path still BFF-only; `/internal/` `404` | Config/edge/listener evidence |
| Legacy direct opt-in (negative boundary) | On a disposable non-claim attempt only, attempt `?proxied=false` without opt-in / with misplaced `[secrets]` key | Refused; top-level gate only; do not enable or claim legacy path | Refusal only; production lab remains off |

Key rotation/rollback uses one active keypair and a single-key verifier; there
is no online dual-key overlap. Capture the deliberate cutover window and
account for it in probe continuity evidence (expected fail-closed during
mismatch, not an unhandled outage).

### 4.5 Compatibility, limits, drain, and backpressure matrix

| Area | Test procedure | Expected behavior |
|---|---|---|
| Old agent/typed unavailable | Use pre-capability agent or remove advertisement on disposable node; attempt console/boot-log | `503 CONSOLE_ROUTE_UNAVAILABLE`; no `:8444` dial/fallback; other nodes unaffected |
| VM stop/shutdown/delete drain | Attach console/stream output, then `vm stop`/shutdown and `vm delete` via API; observe session close and agent cleanup | Session closes/drains promptly; no leaked PTY/session counters; audit `console.close`; VM/agent healthy afterward |
| Reconnect | Close/reopen console repeatedly, including right after stop/delete failure paths | New attach requires new ticket; stale tickets/streams refused; reconnect works within rate/capacity limits |
| Backpressure/lossy lag | Slow consumer / tiny output channel test support or large serial flood; observe bounded buffering | Bounded output/input channels, lossy live lag behavior, no unbounded memory growth; no host/CP OOM; stream remains responsive or closes typed |
| Per-VM connection rate limit | Two attaches to same VM within 2 s | Second refused `CONSOLE_RATE_LIMITED` (429 mapping); after cooldown allowed |
| Per-VM/per-user/per-node concurrency | Second session to same VM; sessions across VMs/users/nodes near limits | Same-VM cap refused `CONSOLE_CAPACITY_EXCEEDED`; per-user 8, per-node 64 enforced; limits reset on close |
| Frame size | Send >64 KiB text/frame (test harness) and normal large output | Rejected/closed typed; output split into bounded frames; no oversized frame accepted |
| Resize bounds | Initial `0/0` accepted to keep size; mid-session 0 or >1000 cols/rows | Initial 0/0 accepted; invalid mid-session resize refused typed `CONSOLE_INVALID_ARGUMENT`; valid 1..=1000 applied |
| Idle timeout | Idle session beyond 300 s (or shortened test harness only if clearly labeled non-live; live uses configured 300 s) | Session closed on idle timeout; cleanup/audit close emitted |
| Scrollback | Reconnect to a VM with output history | Bounded scrollback replay in chunks; no unbounded growth; lossy lag semantics documented |
| Boot-log bounds/truncation | Force >256 KiB and >500 lines log tail | Response is a bounded tail and `vm_id` matches request; gRPC/agent transport sets internal `truncated_bytes`/`truncated_lines`, but `POST /v1/vms/console` currently omits them from JSON `{vm_id, content, lines}` (record BFF serialization as implementation gap/follow-up) |
| Boot-log path/traversal/symlink | Inject/attempt path-like `vm_id`, traversal, symlink/sibling/alternate log path in test fixture | Refused typed (`CONSOLE_INVALID_VM_ID` / `CONSOLE_BOOT_LOG_REFUSED` / invalid argument); never reads outside VM log |
| Replay set pressure | Fill consumed-ticket set to capacity on disposable agent test/fixture | Fails closed `CONSOLE_REPLAY_SET_FULL` / typed refusal rather than evicting unexpired jti |
| Audit/metric content-free | After mixed valid/invalid matrix, export audit and metrics | Allowlisted actions/fields only; no ticket/frame/boot-log content, no raw secret/error text; metric labels bounded |
| Reconnect after agent restart | Restart agent (planned, on disposable node) mid-idle; attach again | Old session drained/closed; new session requires fresh ticket; node healthy |

### 4.6 No-`:8444` / no-new-port exposure proof

Capture before/after listener, firewall, config, and network scans on CP and
every compute node:

```bash
# Listeners and owning processes (no 0.0.0.0/[::] :8444; :8444 only 127.0.0.1
# on agent roles if enabled by legacy default; absent on CP-only role)
ss -ltnup
ss -ltnp | grep -E ':(8443|8444|9443)\b' || true

# Firewall/ruleset snapshots
sudo nft list ruleset 2>/dev/null || true
sudo iptables-save 2>/dev/null || true

# Config/edge checks
grep -RIn --exclude='*.db*' 'agent_ws_address\|console_legacy_direct_enabled\|8444' \
  /etc/chv /etc/nginx 2>/dev/null || true
```

Then prove externally from the control-plane network segment and an untrusted
lab host/guest:

- TCP connect to `<node>:8444` fails/refused/times out; no process listens on a
  non-loopback 8444 address; packet capture/firewall logs show no accepted
  connection to 8444.
- Compare `ss -ltnup` against baseline: no new listening port was added on
  nodes or CP for console/boot-log; only existing management mTLS `:9443`
  (restricted to CP/management network) is reachable from CP, and `:443` edge
  remains the browser surface.
- nginx/example config matches `/ws/vms/[^/]+/[^/]+/console` forwarded
  unchanged to `127.0.0.1:8080`, no per-node `IP:8444` map entries, `/internal/`
  returns `404`; legacy `chv-console-backends.conf` not referenced.
- `console_legacy_direct_enabled` is false and no `agent_ws_address` is set
  for the managed path. Browser/CLI `?proxied=false` attempts fail closed.

### 4.7 Nginx-free serial-console proof or explicit `#1345` limitation disposition

The managed relay is implemented to be served by the binary's existing HTTP
listener (`[http_tls]` on packages/quick-install or configured directly), not
only behind nginx. Prepare the proof on the direct CP `[http_tls]` path:

1. On a fresh control-plane host (or container/VM shape matching package
   layout), install without nginx in the request path: stop/disable nginx (or
   use the binary `[http_tls]` configuration from packages/quick-install),
   set `http_bind = "0.0.0.0:443"`, cert/key, `CHV_COOKIE_SECURE=1`,
   `[webui] enabled = true`, signing key path, and management transport
   (UDS single-host or `:9443` multi-host).
2. Capture `ss -ltnp` proving `chv-controlplane` (not nginx) owns `:443` and
   `:8080` is not the browser surface; confirm `nginx` process/unit is
   inactive/absent or at minimum not in the path; `curl`/browser connects to
   `https://<cp>/` with expected CSP/HSTS and WebUI loads.
3. Run browser and `chvctl` serial-console plus boot-log end-to-end through
   `wss://<cp>/ws/vms/{node_id}/{vm_id}/console` and `POST /v1/vms/console`,
   with audit/metrics checks and no `:8444` fallback.
4. Verify installed-edge path separately (nginx proxy-only edge) as §4.2;
   record differences in CSP ownership (binary always owns CSP; nginx passes
   through) and `/internal/` 404.

If the direct binary `[http_tls]` nginx-free path cannot demonstrate the
serial console on the candidate for an environmental or product reason, do
**not** expose `:8444`, add a port, or enable legacy direct mode. Instead
record a precise limitation proposal for `#1345` (what fails, exact
candidate/command/logs, browser/CLI scope, and why the installed-edge path
does/does not cover it) for explicit maintainer disposition. No limitation is
accepted by this prep document.

### 4.8 Secret/log/metrics scans

- Scan CP/agent/nginx logs, browser devtools/network captures, CLI output,
  WS handshake traces, error responses, audit exports, DB exports, and metrics
  scrape for:
  - ticket values (`chv:console`/`chv:console-log` JWT strings), authorization
    headers/subprotocol values, console frame/boot-log content;
  - signing private key PEM/value outside CP's root-only configured file;
    verification private key never present on nodes;
  - `jwt.secret` values, join tokens, or admin passwords.
- Confirm logs record only bounded metadata (node/VM/result/reason class/jti);
  no ticket or frame payloads; metric label cardinality bounded (no VM ids in
  high-cardinality labels beyond documented allowlist, no ticket/secret).
- Confirm URLs/history/access logs contain only the path
  `/ws/vms/{node_id}/{vm_id}/console` with no query token; WebSocket
  subprotocol carries the ticket only in the header.

### 4.9 W3 pass criteria and stop conditions

W3 evidence is ready for review only when:

- candidate/capture identity, host guard, and preserved attempts are complete;
- single-host UDS and multi-host mTLS console/boot-log pass on both direct CP
  `[http_tls]` and installed-edge paths (or each unexecuted path is explicitly
  dispositioned);
- ticket/authz/rotation/revocation, compatibility/limits/drain/backpressure,
  and audit/metric content-free matrices pass with exact codes recorded;
- no-`:8444`/no-new-port listener, firewall, external-scan, and nginx-scope
  proof is captured;
- nginx-free direct binary serial-console proof is captured or a concrete
  `#1345` limitation disposition is documented for maintainer decision;
- secret/log/metrics scans are clean; no gate is enabled, no legacy mode is
  turned on, and `[CODE-SUPPORTED, UNQUALIFIED]` remains truthful.

Stop conditions are the common set in §2.5 plus any accepted cross-node/replay/
expired ticket, any `:8444` fallback, any key material on a node, any ticket
leak, any hidden new listener, or any failed old-agent refusal that attempts
`:8444`.

## 5. Phase 4 — concrete open decisions and required test/threat-model work

No decision in this section is approved or implemented. Each item requires a
new ADR/design record, implementation PR, tests, and qualification evidence
before any associated claim or enablement.

### 5.1 Per-node console trust (`#1348` / `#1345` coordination)

Current state: the control plane holds a single CP-only Ed25519 signing key
and every agent holds the matching public verification key; tickets bind
`node_id`/`aud`/`sub`/`jti`; joined nodes have `console_enabled = false` and
no `jwt.secret`. Phase 4 targets per-node console signing/audience-scoped
tokens (ADR-029 §6.1) so joined nodes can enable console safely without shared
`jwt.secret`.

Open decisions to record in an accepted ADR/design before implementation:

1. **Key ownership/distribution model:** whether per-node trust means
   node-specific verification keys signed by a CP root, per-node ticket
   signing keys held only on CP, or audience/key-id (`kid`) scoping with a
   rotation/overlap design. Decide how a compromised CP key is contained and
   whether per-node key rotation needs overlay/dual-key verification (unlike
   the current single-key verifier).
2. **Token claim/audience schema:** exact `node_id`/`kid`/audience/node
   binding, expiry/leeway, replay set, and whether boot-log and interactive
   audiences remain domain-separated per node.
3. **Joined-node enablement switch:** exact config/capability gate and default
   (must remain default-off until separate enablement approval); how
   `console_enabled = false` posture transitions, and what happens when keys
   are missing/mismatched.
4. **Revocation/rotation semantics:** node credential revocation vs console
   verification key removal, CP signing-key compromise drill, mixed-version
   node behavior, and rollback path without HS256/shared-secret fallback.
5. **Coordination with `#1345`:** direct CP `[http_tls]` browser/WSS behavior,
   nginx-free path, CSP ownership, and `/ws/vms/...` path contract remain
   compatible; any limitation disposition must be shared.

Required test/threat-model work:

- CP never holds node signing private keys on joined nodes; a node cannot mint
  tickets accepted by itself or another node; stolen ticket is single-use and
  short-lived; cross-node/audience/subject/expiry/jti/replay all refused.
- Rotation/rollback/missing-key/mismatch tests on both CP and all agents, with
  no HS256 fallback and no plaintext `:8444` fallback.
- 3-node nested-KVM lab: join, rotation, revocation, reboot, and console trust
  with per-node material; no capability claim beyond evidence tier.

### 5.2 WebUI CSR migration to token-only flow

Current state: WebUI Add host returns an Option B one-time bundle containing
a CP-minted short-lived bootstrap-class private key for compatibility; the CLI
one-liner already uses token-only CSR enrollment where node private keys never
leave the node.

Open decisions:

1. **Migration sequencing and compatibility window:** how long Option B bundle
   compatibility remains for existing agents/installers, whether a WebUI
   invitation can issue a token-only prompt/bundle with no private key, and
   the exact deprecation/sunset date or version gate. Preserve a documented
   compatibility adapter rather than silently breaking older agents.
2. **Invitation UX/trust anchor:** how the browser displays/copies a token-only
   one-liner or command (prompt-only token, pinned CP CA fingerprint, checksum
   verification), how admin/CSRF/no-store/rate-limit/audit semantics remain
   identical, and how no secret enters URL/storage/console/logs.
3. **Claim/CSR semantics:** confirm token binding, node id/advertise binding,
   CSR validation, cert class (`bootstrap` vs `managed`), retirement semantics,
   and whether invitation bootstrap cert issuance is removed or retained
   behind an explicit compatibility window.
4. **Open enrollment-plan §9 items still open:** exact marker encoding and
   legacy unmarked-cert cutoff (`CHV_STRICT_NODE_CERT_CLASS`), exact caps/rate
   limits and reason field behavior, active/passive `0117` rollout order, and
   legacy token default disposition.

Required test/threat-model work:

- Token-only WebUI path from browser invitation → one-liner/bundle → fresh
  node CSR enrollment with CP never receiving node private keys; verify
  Option B compatibility behavior and typed refusal after retirement; no CP
  CA private key or `jwt.secret` in bundle/DB/logs/audit; concurrent
  enroll/cancel race; replay/retired bootstrap refusal; CSRF/authz/no-store.
- Threat model for browser token handling, copy/download persistence, shell
  history/argv exposure, and CA fingerprint verification.

### 5.3 Legacy bootstrap retirement (`/internal/bootstrap-token` and script certs)

Current state: legacy manual flow uses `scripts/mint-node-bootstrap.sh` /
`scripts/gen-node-bootstrap-cert.sh` + `POST /internal/bootstrap-token`
(loopback-only, edge-blocked) or offline SQLite insert; unmarked legacy
certs stay compatible while `CHV_STRICT_NODE_CERT_CLASS` is unset/false.

Open decisions:

1. **Compatibility window and sunset/disable switch:** exact bounded window
   and operator-visible deprecation warning for legacy `/internal/bootstrap-token`
   seeding and `mint-node-bootstrap.sh`/`gen-node-bootstrap-cert.sh`/manual
   unbound enrollment; define a config/env sunset switch (and default-off
   behavior after sunset) that disables the legacy route/scripts path without
   breaking explicit documented compatibility before the cutoff.
2. **Legacy unmarked cert policy:** choose and document the managed-marker
   rollout policy, operator-visible list of unmarked serials/serials at risk,
   exact cutoff/config gate and refusal behavior on steady-state/rotation/
   bootstrap paths; ensure no collateral denial of managed certs.
3. **Script/output updates:** shorter TTL, bootstrap-class marker
   (`chv-cert-class=bootstrap`), clear deprecation text pointing to WebUI/CLI
   online flow, and removal/disable path for script-generated bootstrap
   private keys; update security model/runbooks/DEPLOYMENT/OPERATIONS.
4. **Route hardening:** keep `/internal/bootstrap-token` loopback-only and
   edge-blocked (`404` through nginx/edge), ensure WebUI/one-liner never uses
   it, and test that proxied remote requests cannot reach the handler; define
   what happens when the disable switch is on.

Required test/threat-model work:

- Legacy flow works only inside the documented window; sunset switch makes
  `/internal/bootstrap-token` and legacy unbound/script enrollment fail closed
  while managed enrollment continues; `/internal/` edge/proxy isolation test;
  no secret leakage in denial/audit/logs.
- Marker/cutoff matrix for unmarked, bootstrap-class, and managed certs on
  bootstrap, steady-state, rotation, and report RPCs; canonical serial
  normalization/retirement; no collateral denial.
- Legacy tooling deprecation tests and documentation link checks.

### 5.4 Joined-node console posture

Decision required: whether joined-node `console_enabled = false` remains a
permanent invariant or a default that may change only after §5.1 per-node
console trust is implemented, tested, and separately approved. Until then:

- joined nodes must not receive `jwt.secret` or materialize `/etc/chv/jwt.secret`;
- the legacy loopback console listener/shared-secret fallback stays off;
- the managed EdDSA RPC path is the only prospective enablement path and
  requires configured CP/agent console key material and `console.rpc-v1`;
- documentation/troubleshooting must state console is unavailable on joined
  nodes and never suggest copying `jwt.secret` or exposing `:8444`.

Required test/threat-model work: joined-node config/secret absence scans,
console unavailable typed refusal unless explicitly configured with hardened
keys, migration/upgrade behavior for both new and legacy nodes, and 3-node
lab verification alongside key rotation/revocation/reboot.

### 5.5 Phase 4 evidence and decision record

Record each Phase 4 decision in an accepted ADR/design or dated decision
record with: exact state before/after, compatibility window/sunset date,
threat model and test list, migration/rollback/upgrade notes, capability
gate/token status (must remain default-off until separate enablement), and
required 3-node nested-KVM evidence for join/rotation/revocation/reboot and
console trust. No Phase 4 implementation starts from this prep document
alone; approval and implementation are separate work.

## 6. Handoff to qualification evidence and approval gates

After a live W2 or W3 run, write a new evidence doc under `docs/evidence/`
(not this prep doc) satisfying the
[claim plan §1.2](2026-12-30-claim-approval-and-qualification-plan.md) and
G0–G4 gates: exact candidate/commit/tree, host/kernel, `/dev/kvm`, artifact
hashes, commands/durations, pass/fail totals, preserved attempt history,
archive/manifest provenance, host-guard before/after, independent read-only
review, and maintainer/security approval as applicable. Keep issues open while
evidence, Phase 4 decisions, enablement rulings, or required limitation
dispositions are missing; use `Refs #1350`, `Refs #1348`, `Refs #1345` in
commits/PRs unless closure is explicitly approved.

## 7. Local validation of this preparation slice

This document itself is validated only by lightweight offline repository
checks (no live/lab commands): `git diff --check`,
`python3 -B scripts/check-release-status.py --check`,
`python3 -B scripts/check-docs-links.py docs/plans/2026-12-30-w2-w3-qualification-prep.md`
(and the `make docs-check` suite if run). Passing these checks only proves the
document is well-formed and consistent with current repository links/status;
it does not qualify or approve any capability.

Residual gaps intentionally left for the live lanes: all W2/W3 execution and
evidence capture, Phase 4 decisions/implementation, explicit `#1345`
nginx-free limitation disposition (if any), BFF serialization of boot-log
`truncated_bytes`/`truncated_lines` metadata, and issue closure/enablement.

# Issue #1345 — Nginx-Free Serial-Console Limitation Proposal (Draft, Not Accepted)

**Date:** 2026-12-30
**Status:** draft limitation proposal and decision preparation only. This
document does **not** accept, waive, close, or resolve `#1345`, and it changes
no production code, configuration, default, capability token, advertisement,
proto/generated Rust, migration, installer behavior, release status, support
matrix, pin, claim, enablement, or issue state. No live lab/KVM/host-mutating
command was run to produce it.

**Baseline:** `origin/main@f76c3706` (branch
`docs/1350-1348-phase4-trust`). Release truth is unchanged: stable `v0.3.0`,
candidate `v0.4.0-rc.23`, `qualified: false`; multi-host and the managed
console/boot-log relay remain `[CODE-SUPPORTED, UNQUALIFIED]` and default-off
(see [`docs/release/status.yaml`](../release/status.yaml)).

**Tracking issue:** [#1345](https://github.com/o3kio/chv/issues/1345)
**Related:**
[ADR-058](../specs/adr/058-console-trust-and-enrollment-hardening.md),
[ADR-029](../specs/adr/029-multi-host-dispatch.md) §6.1–§6.2,
[ADR-044](../specs/adr/044-webui-architecture-boundary.md),
[W2/W3 qualification preparation plan](2026-12-30-w2-w3-qualification-prep.md)
§4.1/§4.2/§4.7,
[#1348 console transport safety analysis](2026-12-29-1348-console-transport-safety-analysis.md),
[`docs/DEPLOYMENT.md`](../DEPLOYMENT.md#serving-the-web-ui-in-package-mode),
[`docs/OPERATIONS.md`](../OPERATIONS.md), and
[`docs/examples/nginx/README.md`](../examples/nginx/README.md).

## 1. Why this proposal exists

The earlier `#1345` fixes (`#1356` CSP bootstrap hashes, `#1361` proxy-only
nginx examples and binary `[http_tls]` documentation plus browser login/CSP
smoke) closed the basic WebUI/API nginx-free gap. What remains open is the
**serial-console** acceptance criterion: either demonstrate a supported
nginx-free serial-console path on the candidate through the control-plane
binary's own TLS listener (`[http_tls]`), or obtain explicit maintainer
acceptance of a documented direct-mode limitation.

Two things must be kept separate:

1. **Code/doc intent:** the managed `#1348` relay terminates the browser
   WebSocket and boot-log HTTP request at the control-plane/BFF HTTP surface
   (binary `[http_tls]` listener or nginx edge) and dispatches over the
   existing agent mTLS `:9443`/UDS transport. The listener serves
   `/ws/vms/{node_id}/{vm_id}/console` and `POST /v1/vms/console`. No `:8444`
   or new node port is needed.
2. **Evidence:** no live candidate proof of browser/CLI serial console and
   boot-log through the **direct binary `[http_tls]` path with nginx absent or
   not in the request path** has been captured. Code inspection and package/CSP
   smoke are not that proof.

The older issue assumption of routing browsers to node `:8444` is superseded by
the maintainer no-new-port/safety constraint in the
[#1348 analysis](2026-12-29-1348-console-transport-safety-analysis.md). This
proposal must not be used to reintroduce `:8444` exposure, a per-node nginx
`IP:8444` map, legacy direct mode, or a new node port.

## 2. Current truth and the nginx-only edge workaround

What is documented/supported today, with its limits:

- **Basic WebUI/API is nginx-free-capable:** the control-plane binary serves
  the static UI, SPA fallback, API, BFF, security/CSP headers, and HSTS with
  `[webui] enabled = true` and `[http_tls]` (packages/quick-install default).
  The binary owns the CSP and inline-bootstrap hashes; nginx must not override
  `root`, CSP, or hashes.
- **Installed edge (nginx proxy-only) workaround:** `scripts/install.sh`
  installs nginx as a TLS edge that proxies `/` and `/ws/vms/...` unchanged to
  `127.0.0.1:8080`, forwards the BFF console WebSocket route, returns `404`
  for `/internal/`, and passes through the binary's CSP. This is the only path
  exercised by the current package/installer examples and the older browser
  smoke, which does not establish a live end-to-end serial-console proof on
  the nginx-free direct binary path.
- **Managed relay is unqualified:** `console_legacy_direct_enabled` defaults
  to `false`. Without a configured hardened CP signer, the managed route fails
  closed with `503 CONSOLE_ROUTE_UNAVAILABLE`. Agent `console.rpc-v1`
  advertisement follows `console_rpc_available()`: a configured verification
  key enables the hardened EdDSA RPC path even with `console_enabled = false`,
  while a default-enabled single-host agent with no verify key is a bounded
  legacy HS256 compatibility exception that still advertises `console.rpc-v1`.
  Joined nodes keep `console_enabled = false`, have no `jwt.secret`, and
  materialize no `/etc/chv/jwt.secret` or `/etc/chv/jwt_secret`; without a
  verification key they install no console service, advertise no capability,
  and fail closed with `503 CONSOLE_ROUTE_UNAVAILABLE`. Capability
  advertisement alone therefore does not prove hardened Ed25519 trust: in a
  mixed CP-hardened / single-host-legacy state the capability gate can pass
  and the agent rejects the EdDSA ticket with `401 CONSOLE_TICKET_INVALID`
  (fail-closed, no authentication bypass). None of this has been qualified
  live on three nodes or accepted as a release claim.
- **No nginx-free serial-console runbook evidence:** the runbook steps exist in
  [W2/W3 qualification prep](2026-12-30-w2-w3-qualification-prep.md) §4.7, but
  they are preparation steps for a future exclusive lab slot, not results.

## 3. What must be proven on the nginx-free direct-CP path

If maintainers choose to resolve the criterion by proof (recommended first
path; Option A in ADR-058 §8), the future live run must capture all of the
following on the named candidate with nginx stopped/disabled or absent from the
request path:

1. **Listener ownership and no-extra-port proof:** `ss -ltnp` (and firewall /
   external scan) shows `chv-controlplane` owns `:443` (or the configured
   `http_bind`) with `[http_tls]`; `:8080` is not the browser surface;
   `nginx` is inactive/absent or demonstrably not in the path; no `:8444`
   non-loopback listener and no new node port/listener exists; agent mTLS
   `:9443` or UDS is the only console transport to the node.
2. **Binary-served WebUI/API/login/CSP/HSTS:** `https://<cp>/` loads login and
   UI shell; CSP is emitted by the binary with per-build inline-bootstrap hashes
   and no `'unsafe-inline'`; HSTS is present; session cookie has
   `Secure`/`SameSite` as configured; `/internal/bootstrap-token` is not
   reachable as a browser/remote surface (direct binary refuses non-loopback;
   edge path, if tested separately, returns `404`).
3. **Serial-console end-to-end:** authenticated VM owner opens the serial
   console over same-origin
   `wss://<cp>/ws/vms/{node_id}/{vm_id}/console`; ticket travels only in
   `Sec-WebSocket-Protocol`, never URL/history/logs; deterministic serial
   marker passes both directions; non-owner/other-node/expired/replayed ticket
   and missing-key cases fail with typed refusals (including
   `503 CONSOLE_ROUTE_UNAVAILABLE` where applicable) and never fall back to
   `:8444`, legacy HS256, or a CP-local file read.
4. **Boot-log end-to-end:** authenticated owner/authorized caller obtains the
   deterministic boot-log marker via `POST /v1/vms/console` (or the current
   route contract) through the binary listener, with path/symlink/size-bound
   refusals and content-free audit/metrics; non-owner/unauthorized/remote-node
   behavior matches the contract without CP-local file reads.
5. **Audit/metrics/secret/no-content checks:** audit records bounded
   metadata only (no ticket value, frame, boot-log content, secret, or host
   path); logs/proxy/browser history/error bodies contain no ticket or
   `jwt.secret`; joined-node secret scans show no `jwt.secret`/private key
   materialization; signing private key stays CP-only.
6. **Installed-edge comparison:** run the installed nginx proxy-only edge path
   separately and record differences (CSP ownership remains binary; nginx
   passes through; `/internal/` `404`; same relay routes). The nginx-free proof
   is not inferred from the edge path or vice versa.
7. **Exact candidate/commands/logs:** record commit, package artifacts/checksums,
   config shapes, command transcripts, timestamps, and any failures unchanged.
   Passing unit/integration/package smoke tests are pre-work, not this proof.

## 4. What must be accepted if proof is not captured

If the direct binary `[http_tls]` nginx-free path cannot demonstrate the serial
console on the candidate for a specific environmental or product reason, do
not expose `:8444`, add a port, enable legacy direct mode, or weaken the relay
to make it pass. Instead, maintainers must explicitly choose and record one of
the following dispositions:

- **Option B — Explicit documented limitation:** accept that the qualified
  serial-console/boot-log topology requires the installed nginx proxy-only TLS
  edge (or another named TLS edge), while basic WebUI/API may remain
  nginx-free. The limitation must be truthful in deployment/operations material,
  state exactly which features are edge-dependent and why, and update `#1345`
  acceptance criteria through an explicit decision. Basic WebUI/API remains
  supported via binary `[http_tls]`; this option is **not** a claim that direct
  binary serial console works.
- **Option C — Narrower support statement:** state that nginx-free direct mode
  supports only basic WebUI/API and does not support serial console/boot-log,
  and that managed console requires the installed edge. This is a smaller,
  honest claim than B but still requires maintainer decision and doc/claim
  updates; it does not resolve any code defect by itself.
- **Option D — Rejected workaround:** exposing `:8444`/new port, per-node
  `IP:8444` maps, `?proxied=false`, or legacy shared-secret/direct mode to
  bypass the issue. Rejected on security and maintainer-constraint grounds.

Any disposition must include: the exact candidate/command/logs showing what
failed or was not attempted; browser vs CLI scope; the truth about the
installed-edge path; why the limitation is safe and what security boundaries
remain (no `:8444`, CP-only signing, fail-closed missing keys, no
`jwt.secret`); and the follow-up issues/docs required before any claim change.
No limitation is accepted by this draft.

### 4.1 Draft limitation text for maintainer disposition (NOT ACCEPTED)

The following is only illustrative draft wording, shown so maintainers can
accept, edit, or reject it explicitly. It is not effective and must not be
quoted as current product documentation until a separate approved change
records the decision:

> Managed serial console and boot-log relay over the browser surface are
> `[CODE-SUPPORTED, UNQUALIFIED]` and default-off. The binary `[http_tls]`
> listener can serve basic WebUI/API and the same-origin BFF routes without
> nginx. Until a live nginx-free serial-console/boot-log proof is captured on a
> qualified candidate, the managed console deployment guidance requires the
> installed proxy-only nginx TLS edge (or an equivalent TLS edge) in front of
> the BFF; nginx-free direct binary serial console is not claimed. No node
> `:8444` exposure, new node port, or legacy direct mode is used or supported
> as a workaround.

## 5. Truthful non-claims

- This document is a **draft proposal**; it accepts no limitation, approves no
  option, closes/waives no acceptance criterion, and changes no code, config,
  default, test, claim, release status, or issue state.
- No live nginx-free or installed-edge serial-console/boot-log run was executed
  for this document. No statement here is a qualification result or evidence
  that `#1345`, `#1348`, or `#1350` is solved.
- Basic WebUI/API nginx-free behavior and package/CSP/browser-login smoke do
  **not** prove nginx-free serial console or boot-log; they are separate
  surfaces.
- The installed nginx edge workaround is not evidence that the direct binary
  path fails or succeeds; it is the currently exercised deployment topology.
- Managed console/boot-log remains `[CODE-SUPPORTED, UNQUALIFIED]`,
  default-off, manual-key, and fail-closed when keys/capability are missing;
  multi-host remains `[CODE-SUPPORTED, UNQUALIFIED]`; joined-node console
  remains unavailable; `#1345` remains open.
- No `:8444` exposure, new node port, legacy direct mode, `jwt.secret`
  distribution, CP-minted node private key, or weakened security boundary is
  proposed or approved.

## 6. Open Maintainer Decisions (None Approved)

1. **Disposition choice:** run/capture the live nginx-free direct-CP proof
   (Option A) or explicitly accept a documented limitation/support statement
   (Option B or C); do not use Option D.
2. **If proof fails:** exact limitation wording, scope (browser, `chvctl`,
   boot-log, package vs manual install), and which docs/contracts/acceptance
   criteria change.
3. **Evidence ownership:** exclusive lab slot, candidate build/package, host
   shape (fresh host vs container/VM matching package layout), and evidence
   document location under `docs/evidence/` with the claim gates from the
   [claim approval plan](2026-12-30-claim-approval-and-qualification-plan.md).
4. **Support statement:** whether nginx-free direct mode is documented as
   basic WebUI/API only, and whether the installed nginx edge is the sole
   supported managed-console topology until further work.
5. **No-workaround confirmation:** confirm the no-`:8444`/no-new-port and
   no-legacy-direct-mode boundaries remain absolute for this issue.

## 7. Suggested Next Step (Not Started Here)

Under a future exclusive lab slot, execute
[W2/W3 prep §4.7](2026-12-30-w2-w3-qualification-prep.md) on the named
candidate for the direct binary `[http_tls]` path and record results (including
failures unchanged). If it passes, prepare a separate evidence/claim change
for maintainer review; if it cannot be captured, bring the exact
candidate/command/log record and this draft limitation proposal to maintainers
for an explicit Option B/C decision in a separate change.

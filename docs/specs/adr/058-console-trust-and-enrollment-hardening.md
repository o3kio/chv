# ADR-058 — Per-Node Console Trust, Joined-Node Enablement, and Enrollment Secret Retirement

## Status

**Proposed (2026-12-30) — decision and threat-model preparation only.**

This ADR is **not accepted** and is **not implemented**. It records concrete
decision options, tradeoffs, recommendations, a threat model, stop conditions,
and open maintainer/security decisions for Phase 4 of the W2/W3 work
(`#1350` online node enrollment and `#1348`/`#1345` console/boot-log relay).

**Current-truth note (2027-01-02):** maintainer Decision C on `#1345` accepted
the direct-binary limitation boundary: direct binary `[http_tls]` supports
basic WebUI/API only, while browser and `chvctl` serial console and boot-log
access require the installed proxy-only nginx TLS edge; the edge alone does
not enable or qualify the managed relay. `#1345` closes via the decision-closure
PR once merged, and `#1348`/`#1350` remain separate. The preparation-time
`#1345` option analysis and "remains open" statements below are preserved as
the proposal history, not current status. See the
[2027-01-02 open decision requests](../../plans/2027-01-02-open-decision-requests.md)
§3.

Nothing in this document approves a choice, changes production behavior,
proto/generated Rust, migrations, capability tokens, advertisements,
default-off gates, installer defaults, operator keys, release status, support
matrix, pin, or qualification claim, and it does not close any issue. No live
KVM/lab/qualification command was run for this document. All recommendations
below are proposals for explicit maintainer/security disposition; until such
disposition and a separate implementation/qualification change exist, the
current default-safe behavior remains in force.

Relationship to existing decisions:

- **Amends nothing yet; builds on** [ADR-029](029-multi-host-dispatch.md)
  §6.1–§6.2, [ADR-002](002-control-plane-boundary.md),
  [ADR-044](044-webui-architecture-boundary.md), and
  [ADR-057](057-graphical-console-proxy.md).
- **Complements** [ADR-050](050-retire-legacy-authority.md)'s bounded
  compatibility-window pattern for legacy authority retirement.
- **Driven by** the
  [#1350 node enrollment plan](../../plans/2026-12-29-webui-node-enrollment-plan.md),
  the [#1348 console transport safety analysis](../../plans/2026-12-29-1348-console-transport-safety-analysis.md),
  the [W2/W3 qualification preparation plan](../../plans/2026-12-30-w2-w3-qualification-prep.md),
  and the [gap-closure progress plan](../../plans/2026-12-30-gap-closure-and-implementation-progress-plan.md).
- **Coordinates with** the draft [#1345 nginx-free serial-console limitation
  proposal](../../plans/2026-12-30-1345-nginx-free-serial-console-limitation-proposal.md).

## Context

As of baseline `origin/main@f76c3706`, the relevant implemented state is:

1. **Managed console/boot-log relay is `[CODE-SUPPORTED, UNQUALIFIED]` and
   default-off.** The browser WebSocket terminates at the control-plane/BFF
   HTTP surface (`/ws/vms/{node_id}/{vm_id}/console`); the node side rides
   additive `ConsoleService` RPCs (`AttachConsole`, `ReadBootLog`) on the
   existing agent mTLS TCP listener (`[agent.grpc]`, default `:9443`) or the
   existing single-host Unix socket. Remote boot-log reads use the same agent
   RPC rather than a control-plane-local file read. No new node port is opened.
2. **Current hardened ticket trust is a single CP-only Ed25519 keypair.** The
   control plane signs 60-second tickets with `EdDSA` when
   `[secrets] console_ticket_signing_key_path` is configured; on the hardened
   path each agent holds only the matching SPKI public verification key at
   `[secrets] console_ticket_verify_key_path`. Claims are `sub` (`vm_id`),
   `username`, `aud` (`chv:console` vs `chv:console-log`), `exp`, required
   `jti`, and `node_id`. Validation enforces exact audience, subject, node
   binding, expiry with 5-second leeway, `nbf` when present, and a single-use
   `jti` replay set that retains entries until `exp + leeway` and fails closed
   at capacity. A hardened verifier accepts only `EdDSA` and rejects legacy
   `HS256`. There are no per-node signing keys today. The separate single-host
   legacy compatibility exception below uses HS256 and no Ed25519 key.
3. **Missing console key material fails closed, with a bounded single-host
   legacy exception.** Default installers do not provision console
   signing/verification keys. Without a configured hardened CP signer, the BFF
   managed route refuses with HTTP `503 CONSOLE_ROUTE_UNAVAILABLE`. On the
   agent, `console_rpc_available()` is true when
   `[secrets] console_ticket_verify_key_path` is configured **or** when
   `console_enabled = true` and topology is not `MultiHost`
   (`crates/chv-config/src/lib.rs`). Concretely:
   - With a configured agent verification key, the agent installs the hardened
     EdDSA verifier (even when legacy `console_enabled = false`, the
     joined-node posture) and advertises `console.rpc-v1`; startup logs the
     verifier mode as `mode=ed25519`.
   - Without a verification key on a joined/disabled node
     (`console_enabled = false`) or any `MultiHost` node, the agent installs no
     console service, advertises no `console.rpc-v1` capability, and its RPCs
     return typed `CONSOLE_UNAVAILABLE`; the BFF capability gate refuses with
     `503 CONSOLE_ROUTE_UNAVAILABLE`, never falling back to `:8444` or a
     shared secret.
   - **Single-host legacy exception:** without a verification key, a
     default-enabled single-host agent (`console_enabled = true` by default,
     topology != `MultiHost`) installs the legacy HS256 verifier from the
     single-host compatibility secret and advertises `console.rpc-v1` in that
     compatibility mode. Advertisement therefore proves only that the console
     RPC surface is available, not that hardened Ed25519 trust is configured;
     hardened trust requires the CP EdDSA signing key plus the agent Ed25519
     verification key (`mode=ed25519`).
   - **Mixed-state fail-closed behavior:** CP and agent modes can disagree in
     either direction; both fail closed with no authentication bypass:
     - **CP hardened EdDSA signer + default single-host HS256 agent (forward
       mismatch):** the capability gate can pass and the agent rejects the
       EdDSA ticket with `401 CONSOLE_TICKET_INVALID`; this is not the `503`
       capability-missing path.
     - **CP without hardened signer + hardened Ed25519 agent (reverse
       mismatch):** the managed boot-log and same-origin WebSocket routes
       require a hardened CP signer before minting/forwarding and fail closed
       at the BFF with `503 CONSOLE_ROUTE_UNAVAILABLE`, not an agent `401`.
       Only the explicit legacy-direct opt-in path
       (`console_legacy_direct_enabled=true`) can mint an HS256 ticket directly
       to the agent, where the legacy HTTP listener returns a plain HTTP `401`
       with no typed `CONSOLE_TICKET_INVALID` body.
4. **Joined-node posture is console-disabled.** Nodes enrolled through the
   online add-host/join-token paths start with `console_enabled = false`, omit
   `jwt.secret`, and do not materialize `/etc/chv/jwt.secret` or
   `/etc/chv/jwt_secret`. With `console_enabled = false` the legacy loopback
   console listener/shared-secret fallback stays off. Under current code, a
   configured `console_ticket_verify_key_path` enables only the hardened EdDSA
   RPC path and its `console.rpc-v1` advertisement; this exact enablement
   boundary is itself an open decision below, not an approved change.
5. **Legacy direct console mode is default-off.** `console_legacy_direct_enabled`
   defaults to `false`; `agent_ws_address`, `?proxied=false`, and the
   deprecated nginx `$ws_backend`/`chv-console-backends.conf` map remain
   explicit legacy opt-in only. `console_bind` defaults to
   `127.0.0.1:8444`; no non-loopback exposure or per-node `IP:8444` map entry
   is part of the managed path.
6. **Enrollment has two WebUI/CLI shapes.** The CLI one-liner uses token-only
   CSR enrollment: the node generates its own private keys and the control
   plane never receives or stores node private keys. The WebUI Add-host flow
   currently returns an Option B one-time bundle containing a CP-minted,
   short-lived bootstrap-class private key for compatibility with existing
   agents/installers. Both flows exclude `jwt.secret` and do not automatically
   materialize it on joined nodes.
7. **Legacy bootstrap remains bounded to compatibility.** The legacy manual
   path uses `scripts/mint-node-bootstrap.sh`,
   `scripts/gen-node-bootstrap-cert.sh`, and the loopback-only
   `POST /internal/bootstrap-token` seed route (blocked with `404` by the
   nginx/edge) or offline SQLite insertion. Unmarked legacy certificates remain
   accepted while `CHV_STRICT_NODE_CERT_CLASS` is unset/false.
8. **Nginx-free direct-CP serial console is documented but unqualified.** The
   binary `[http_tls]` listener is documented to serve the WebUI/API and the
   same-origin BFF `/ws/vms/...` route, with nginx an optional proxy-only TLS
   edge. `#1345` remains open because a supported nginx-free serial-console
   live proof (or an explicit maintainer limitation disposition) has not been
   captured on the candidate.

## Decision Options, Tradeoffs, and Recommendations (All Unapproved)

### 1. Per-node console trust, key ownership, rotation, revocation, and audience schema

**Non-negotiable invariants for every option:**

- Only the control plane may hold console ticket signing capability. Agents
  must hold public verification material only and must never be able to mint a
  ticket accepted by themselves or another node.
- No fleet-wide `jwt.secret`/`console_jwt` or shared symmetric key may be
  distributed to joined nodes or accepted as the managed cross-host trust root
  once a hardened verification key is configured. No silent `HS256` fallback.
- Tickets remain short-lived (current 60 s TTL, 5 s leeway), single-use via a
  mandatory `jti`, bound to `vm_id`/`username`/`node_id`, and domain-separated
  between interactive console (`chv:console`) and boot-log (`chv:console-log`).
- No transport fallback to `:8444`, legacy direct mode, or a CP-local file read.

| Option | Key ownership / trust | Pros | Cons / residual risk | Assessment |
|---|---|---|---|---|
| **A. Current single CP-only Ed25519 keypair** | CP holds one private key; every agent holds the same public key; `node_id` claim enforces node binding | Simple, already implemented/tested, no per-node key distribution or config fan-out, agents hold no signing material, one fleet-wide rotation drill | One CP signing-key compromise can mint tickets for any node (still requires control-plane/edge carve-out or mTLS path to reach a node); rotation is fleet-wide all-at-once with single-key verifier and no online overlap; no cryptographic per-node key separation | Safe default until decided; acceptable as compatibility baseline |
| **B. Per-node CP-only signing keypairs with key IDs (`kid`)** | CP owns one signing keypair per node (or per node generation); each agent holds only its own node's public verification key | Compromise of one node's signing key material at rest on the CP is scoped to that node; per-node rotation/revocation and staged rollout are possible; nodes still never hold signing keys; no new node port or shared secret | CP still holds all private keys (full CP-host compromise still compromise all nodes unless keys have narrower storage controls); config/key distribution, `kid` advertisement, metadata/DB or key-file lifecycle, key discovery for BFF, rollback/mixed-key behavior, more store/config/test surface | **Recommended target direction, subject to approval**, with current Option A retained as compatibility default until implemented/qualified |
| **C. CP root key signs per-node delegated verification/signing certificates** | Root private key on CP; per-node delegated keys/certs with node binding, validity, and revocation | Explicit hierarchy; can rotate delegated keys without changing trust root; scoped revocation list semantics; nodes still public-only | Highest schema/validation complexity: delegated cert issuance/validation, validity windows, revocation distribution to nodes, rollback, more failure modes; root key still ultimate compromise; risks overdesign for the current fleet size | Defer unless per-node key volume/rotation requirements demand it |
| **D. Node-held ticket signing keys or node-minted tickets** | A signed key or delegated minting capability on each node | Local minting/less CP work | A compromised node could mint tickets accepted by itself or peers; directly violates ADR-029 I9 and least-authority node model; defeats defense-in-depth | **Reject** |
| **E. Per-node shared symmetric (`HS256`) secret** | CP and node share symmetric secret | Simple JWT code path | Requires secret distribution/storage on nodes, node compromise can forge tickets, no audience/node key separation beyond claims, conflicts with "no shared secret on nodes" and hardened verifier rules | **Reject for managed path** |

**Recommended (proposed, unapproved) key ownership and rotation model:**

- Adopt Option B as the target: CP-only per-node signing keypairs (private key
  material never leaves CP-controlled root-only storage), each agent receives
  only its node's public verification key. Retain Option A only as a
  backwards-compatible single-key configuration during rollout if maintainers
  choose; do not require simultaneous migration of existing single-host/edge
  deployments in one step.
- Every newly minted ticket should carry a stable key identifier (`kid`) in
  the JWT header and/or claim so verifiers select the exact node key or
  rotation generation; `kid` must be validated against the node identity and
  must not be usable to select another node's key. Existing tickets without
  `kid` remain accepted only by the legacy single-key verifier during the
  documented compatibility window.
- Signing-key rotation options:
  1. **No-overlap cutover (current model):** generate new keypair, install
     private key on CP and matching public key on the node, restart both;
     mixed state fails closed with typed authentication/route-unavailable
     errors. Simple, but creates a deliberate console outage window; no
     dual-key overlap.
  2. **Bounded overlap with `kid`:** verifier may temporarily hold at most two
     active public keys (`current` plus `previous`) for a bounded overlap no
     longer than ticket TTL + leeway (≤65 s), then prune. Reduces cutover
     outage but adds replay/key-selection/config edge cases and must fail
     closed if `kid` is unknown/ambiguous or overlap expires.
  - Recommendation: start with no-overlap cutover for the first
    implementation or, if maintainers require zero-outage rotation, approve
    bounded overlap only with explicit `kid` validation and expiry tests. Do
    not introduce overlap implicitly.
- Revocation semantics:
  - Node credential/certificate revocation/rotation remains enforced by the
    existing transport layer (`NodeClientPool`, certificate-serial and
    per-node credential checks) before console RPCs; revoking a node must stop
    console/boot-log with the same fail-closed behavior as lifecycle dispatch,
    without affecting other nodes.
  - Per-node console verification key removal/replacement must be explicit
    and fail closed (missing/wrong key → authenticated refusal or typed
    `CONSOLE_ROUTE_UNAVAILABLE`, never legacy fallback). A revoked node must not
    be reachable via a pooled stale channel; no `:8444` fallback.
  - CP signing-key compromise: with Option A, replace the CP keypair on CP and
    every agent, restart, and accept a fleet-wide cutover; with Option B,
    replace the affected node key(s) without distributing any signing key to
    nodes. Agents never held signing capability, so no node signing key needs
    revocation on CP compromise.
  - Rollback restores the previous private/public pair matching the selected
    `kid`/mode and restarts both sides; rollback must never enable `HS256` or
    legacy direct mode.

**Audience / claim schema options:**

| Element | Option 1 (current) | Option 2 (recommended target for discussion) | Tradeoff |
|---|---|---|---|
| Audience | `aud` = `chv:console` or `chv:console-log`; separate node binding via `node_id` claim | Keep the same two domain-separated audiences and require `node_id` claim plus `kid`; optionally add node-scoped audience variant only if maintainers want audience-level node binding | Existing verifier and tests are built around the two audiences; adding node-scoped audience is breaking/new-schema work and must remain domain-separated per `node_id` and operation type |
| Node binding | Required `node_id` claim equals local agent configured id | Preserve required `node_id`, plus `kid` mapped to that node; reject missing/unknown/other-node values before PTY/log IO | Claim check must run before any VM/log access; error must be typed |
| Subject/user | Required `sub` = `vm_id`, required `username`; VM owner/admin authz already enforced by BFF before minting | Preserve; optionally add `iat`/`nbf` and bounded issuer (`iss`) only additively if schema revision is approved | No authorization expansion; BFF remains the user authz authority, agent validates defense-in-depth claims |
| Lifetime/replay | 60 s TTL, 5 s leeway, required unique `jti`, shared consumed set per agent keyed by `jti` through `exp + leeway`, fail closed at capacity | Preserve; ensure replay entries are scoped per agent/node and never evicted while unexpired; do not reset replay domains by audience | Changing TTL/leeway/replay semantics needs explicit approval and tests; current cross-audience shared `jti` set is conservative |
| Boot-log vs interactive | Separate `aud` values; interactive rejected on boot-log and vice versa | Preserve exact domain separation; per-node keys must not weaken it | Must test both directions for every key mode |

**Open decisions for this item:** choose Option A or B (or C) target; exact
`kid` placement/claim/header and node-key storage; whether node-scoped
audiences are added; whether bounded dual-key overlap is allowed; exact error
codes for key mismatch/rotation; compatibility window for old single-key
agents; revocation propagation for per-node verification keys; 3-node lab
evidence for rotation/revocation/reboot. None is approved by this ADR.

### 2. Joined-node enablement/default-off posture and `console_enabled = false` boundary

Current behavior is the baseline: online-joined nodes start with
`console_enabled = false`, no `jwt.secret`, and no `/etc/chv/jwt.secret` or
`/etc/chv/jwt_secret`; the legacy loopback listener/shared-secret fallback
stays off. On those joined/disabled nodes, a configured hardened verification
key enables the EdDSA RPC path and `console.rpc-v1` advertisement even though
`console_enabled = false`; without that key the agent has no console service,
advertises no console capability, and refuses with typed
`CONSOLE_UNAVAILABLE`/`CONSOLE_ROUTE_UNAVAILABLE`. Separately, a non-MultiHost
agent with `console_enabled = true` and no verify key retains the single-host
legacy HS256 compatibility exception and advertises `console.rpc-v1` without
hardened trust; capability advertisement alone must not be treated as proof of
hardened Ed25519 configuration.

| Option | Behavior | Assessment |
|---|---|---|
| **A. Keep joined-node console default-off, explicit per-node operator opt-in after key/trust qualification** | Joined nodes remain `console_enabled = false` with no secret materialization; managed hardened RPC path requires explicitly provisioned CP signing material and node verification material plus `console.rpc-v1`; legacy listener remains off; missing/mismatched keys fail closed | **Recommended default posture**; no automatic enablement |
| **B. Auto-enable when a verification key is present** | Presence of any verification key flips console availability implicitly | **Reject for default**; key presence alone should not be an enablement decision without explicit opt-in/approval, and would recreate silent enablement risk |
| **C. Separate explicit enablement gate layered on key presence** | Require both configured trust material and an explicit per-node/global opt-in (config or capability token) before advertising/accepting console; default false | Strongest default-off posture; requires implementation/proto/config/tests and approval; recommended to evaluate for joined-node enablement once per-node trust is chosen |
| **D. Permanently forbid joined-node console** | Keep `console_enabled = false` as a permanent invariant even after trust work | Simplest security posture, but blocks planned console access for joined nodes forever; maintainers would need to explicitly choose this |

**Recommended (proposed, unapproved):** keep the current default-off posture
and treat `console_enabled = false` + absence of `jwt.secret` as a hard
boundary until maintainers choose between A/C (bounded enablement after trust)
or D (permanent restriction). Any transition must be per-node, explicit,
documented, test-covered, and separately approved; it must never copy
`jwt.secret`, auto-materialize `/etc/chv/jwt_secret`/`jwt_secret`, or enable
the legacy loopback listener/shared-secret fallback. Documentation and
troubleshooting must continue to state that joined-node console is unavailable
and must never suggest copying `jwt.secret` or exposing `:8444`.

**Open decisions:** permanent invariant vs default that may change after
§5.1 trust; exact config/capability gate; whether `console_enabled = false`
must also gate the hardened RPC path in a future change (current code separates
legacy listener from hardened key-driven path); installer/provisioning ownership
of keys (manual remain default until separately approved); upgrade behavior
for existing nodes; audit/visibility of enablement.

### 3. Token-only WebUI CSR migration

Current state: CLI token-only CSR keeps node private keys on the node; WebUI
Add-host still returns an Option B one-time bundle with a CP-minted short-lived
bootstrap-class private key for compatibility.

| Option | Migration shape | Pros | Cons / risk | Assessment |
|---|---|---|---|---|
| **A. Immediate removal of Option B** | WebUI issues token-only prompt/flow; no CP-minted node/bootstrap private key ever | Smallest private-key exposure, simplest long-term model, aligns WebUI with CLI | Breaks older WebUI/installers/agents without transition; no compatibility adapter; operationally risky | Not first choice without migration window |
| **B. Dual-mode with bounded compatibility window** | New WebUI invitations default to token-only CSR (prompt-only token/one-liner with pinned CA fingerprint and checksum); Option B bundle retained only as explicit compatibility path with typed deprecation/expiry/refusal and sunset gate | Preserves old clients during documented window; moves new issuance to node-generated keys; can test both paths and retirement | Two code paths and UX states; must prevent accidental Option B selection/leak; needs version/sunset gate and tests for retired path | **Recommended transition direction, subject to approval** |
| **C. Retain Option B indefinitely** | CP continues minting bootstrap private keys for WebUI joins | Least implementation change | CP holds/mints node private keys contrary to target trust model; expands key-custody and bundle-leak surface | **Reject for target model** |

**Recommended (proposed, unapproved) token-only WebUI flow properties:**

- The invitation produces a one-liner/prompt-only flow equivalent to the CLI
  token flow: short-lived node-bound enrollment token (still never
  `jwt.secret` or steady-state credential), CP CA fingerprint displayed
  out-of-band and verified by the installer, installer checksum verification,
  advertise address/node id binding, and node-generated CSR keypairs. The CP
  never receives or stores node private keys; no CP CA private key or
  `jwt.secret` appears in any bundle/DB/log/audit/response.
- Preserve admin authz, CSRF protection, `must_change_password` refusal,
  rate limits, audit events, and no-store headers
  (`Cache-Control: no-store, max-age=0`, `Pragma: no-cache`,
  `X-Content-Type-Options: nosniff`) on success and error responses. Store the
  token hashed only; show it once; never in URL, `localStorage`,
  `sessionStorage`, console, toasts, analytics, or evidence.
- Threat-model browser/operator handling: browser download persistence requires
  root-only `0600` and deletion after join; object URLs revoked; no secret in
  shell history or process argv (use env/stdin/file prompt); clipboard/screen
  capture/browser extensions are residual operator risks; CA fingerprint
  comparison must be documented as out-of-band. Prompt-only token entry must
  avoid echo/history where practical.
- Keep CSR validation, node/advertise binding, cert class (`bootstrap` vs
  `managed`), serial retirement, and replay/expired/wrong-node refusal
  semantics identical across WebUI/CLI; Option B compatibility, if retained,
  must remain short-lived bootstrap-class, single-use, and retired on
  consume/cancel/expiry, and must fail typed after its sunset.

**Open decisions:** migration sequencing and compatibility duration/version
gate; exact sunset date; WebUI UX (copy one-liner vs prompt/download file);
whether Option B is removed or gated behind explicit compatibility config;
CSR/token claim schema and bootstrap-class retirement; open enrollment-plan
§9 items (marker encoding, legacy unmarked-cert cutoff, caps/rate limits,
active/passive `0117` rollout ordering); browser token handling approval.

### 4. Legacy bootstrap retirement and `/internal/bootstrap-token` 404/no-secret invariants

| Option | Legacy seed route / scripts | Pros | Cons | Assessment |
|---|---|---|---|---|
| **A. Immediate removal** | Delete route and scripts, reject unmarked/legacy enrollment | Cleanest end state, removes unauthenticated loopback seed surface | Breaks documented manual/upgrade runbooks and existing operator scripts without transition | Only after compatibility window/decision |
| **B. Bounded compatibility window + fail-closed sunset switch** | Keep documented legacy behavior only inside a bounded window with operator-visible deprecation warnings; a config/env disable switch makes legacy route/scripts fail closed after sunset while managed WebUI/CLI enrollment continues | Preserves upgrade path, gives an explicit stop mechanism, can be tested on both sides | Must implement/test switch default and post-disable behavior; risk of drift if window is unbounded | **Recommended transition direction, subject to approval** |
| **C. Keep legacy path indefinitely** | No sunset switch | No migration work | Retains long-lived/unmarked cert and loopback seed risks; conflicts with retirement goal | **Reject** |

**Invariants that must hold regardless of option/window:**

- `/internal/bootstrap-token` remains loopback-only and is never used by the
  WebUI or any enrollment one-liner/bundle. The nginx/edge continues to return
  `404` for `/internal/` and must never proxy it; a proxied remote request must
  not reach the handler. On a direct binary listener, a non-loopback caller
  must be refused (current handler returns `403`) and must never receive a
  success/secret response; loopback-only behavior is legacy compatibility, not
  a browser-facing API.
- Responses, errors, logs, audit metadata, events, and evidence never contain
  the token value, hashes in secret-bearing fields, private keys, `jwt.secret`,
  or `BEGIN .*PRIVATE KEY` material. Audit only safe metadata (e.g. non-secret
  identifiers/outcome). No secret in WebUI URLs/storage/console/toasts/logs.
- No offline SQLite writes against a running control plane; legacy seeding must
  not be reintroduced into WebUI/online join flows. No edit of historical
  migrations or fixtures.
- Legacy scripts (`mint-node-bootstrap.sh`, `gen-node-bootstrap-cert.sh`) get
  clear deprecation text pointing to WebUI/CLI online flows, shorter TTL, and
  bootstrap-class marking when updated; removal/disable path must be documented.
- Legacy unmarked certificate policy uses an explicit gate
  (`CHV_STRICT_NODE_CERT_CLASS`) with an operator-visible list of unmarked
  serials at risk, a documented cutoff/refusal behavior on steady-state/
  bootstrap/rotation paths, canonical serial normalization/retirement, and no
  collateral denial of managed certificates. Bootstrapping must still reject
  retired bootstrap serials/tokens deterministically.
- A disable/sunset switch must fail closed with typed refusal while managed
  online enrollment and managed certificate operations continue unaffected;
  tests must cover enabled window, disabled/sunset state, edge isolation,
  replay/retired refusal, and no-secret denial/audit/log output.

**Open decisions:** exact compatibility window/removal version or date;
disable switch name/type/default and refusal shape; whether scripts are removed
or only disabled; marker/cutoff policy and `CHV_STRICT_NODE_CERT_CLASS`
flip default/date; operator inventory/notification; documentation updates and
release timing.

### 5. No `jwt.secret` distribution or CP-minted node private keys

**Recommended (proposed, unapproved) invariants for Phase 4:**

- Never distribute the fleet-wide `jwt.secret` (or any shared user/session/
  console signing secret) to joined nodes, in bundles, generated configs,
  environment copies, DB exports, logs, audit, or installer output. Joined
  nodes must not create/derive `/etc/chv/jwt.secret` or
  `/etc/chv/jwt_secret`, and must not auto-materialize a shared secret from
  enrollment/install flows. An explicit legacy operator-supplied
  `--jwt-secret-file` remains an out-of-band manual compatibility path only,
  never part of WebUI/CLI online enrollment, and must not be used to make
  console tests pass.
- On the token-only CSR path, the CP must never receive, generate, store,
  return, or log node private keys; node key material exists only as
  node-local root-only identity material. The CP CA private key, credential
  encryption key, and `jwt.secret` must never appear in a join bundle or node
  filesystem.
- CP-minted node private keys are allowed today only in the Option B WebUI
  compatibility bundle as a short-lived bootstrap-class credential, and that
  exception must shrink and retire under §3/§4; any future issuance must stay
  explicit, bounded, audited, and never become steady-state managed identity
  material.
- Secret scans are part of qualification (actual secret values scanned in
  process, recording hit counts only, never secret values), and the secret
  absence checks apply on joined nodes and CP DB/files/logs/audit/evidence.

**Options considered:** retain Option B only inside compatibility window with
node CSR default (recommended), remove CP-minted keys immediately (acceptable
only with maintainer-approved compatibility handling), or keep shared
`jwt.secret` distribution (rejected: one node compromise exposes fleet-wide
signing secret). No change to installer defaults or flags is approved here.

**Open decisions:** confirm no `jwt.secret` distribution as a permanent
invariant for all online join and future enablement; approve Option B
compatibility exception duration/sunset; decide whether legacy manual
`--jwt-secret-file` remains documented or gets deprecated; define certification
scans for CP never holding node private keys and zero secret leakage.

### 6. No `:8444`/new node port and `127.0.0.1:8444` listener boundary

| Option | Transport | New node port? | Assessment |
|---|---|---|---|
| **A. Managed BFF relay over existing agent mTLS gRPC/UDS (current ADR-029 §6.1)** | Browser → TLS edge/BFF WebSocket → existing `NodeClientPool` mTLS `:9443` (multi-host) or Unix socket (single-host) → agent `ConsoleService` | **No** | **Recommended and already implemented (unqualified)**; browser never talks directly to agent; no plaintext node listener |
| **B. Expose agent `:8444` directly or via nginx map** | nginx/browser → node `:8444` | **Yes** | Rejected: violates maintainer constraint, plaintext agent listener unless external TLS, relies on firewall/operator discipline, no per-node ticket hardening; legacy opt-in only and must not be enabled to rescue a failure |
| **C. Agent-initiated reverse tunnel over existing outbound CP gRPC** | CP broker ↔ outbound agent stream | No | Not first slice: adds broker, long-lived stream lifecycle, reconnect/resume/backpressure/multiplexing complexity; revisit only for a one-way CP-never-dials topology; does not reduce current `:9443` requirement |
| **D. SSH tunnel/external TCP proxy** | Out-of-band operator tunnel to `:8444` | Usually yes | Not a product design: unauditable, unsupported, still exposes plaintext listener; reject |

**Recommended (proposed, unapproved) listener invariants:**

- No new node port and no `:8444` exposure: `console_bind` remains
  `127.0.0.1:8444` for all-in-one and node roles; loopback-only default must
  not be changed automatically. A future explicit `--console-bind` flag, if
  ever added, must default to loopback and refuse/warn for non-loopback until
  agent-side TLS exists; it must not be required for remote console.
- Agent mTLS `:9443` remains the existing management transport only, restricted
  to the control-plane/management network; single-host uses existing Unix
  socket. No per-node nginx `IP:8444` entries, no legacy direct map reliance,
  no new listener in `ss`/firewall/nftables output.
- Old/missing-capability agents return typed `503 CONSOLE_ROUTE_UNAVAILABLE`
  and the BFF must not probe/dial `:8444` as fallback. Legacy direct opt-in
  remains default-off and must not be turned on for qualification.
- Open decision: whether the loopback `:8444` legacy listener is eventually
  disabled/removed after legacy mode retirement (separate change/approval);
  until then it must stay loopback-only and unused by the managed path.

### 7. Fail-closed `503 CONSOLE_ROUTE_UNAVAILABLE` behavior

The managed route must fail closed on every missing/untrusted/unreachable
condition, with typed errors and no weaker fallback. Current status mapping
(reflected in `console_transport`/BFF handlers and tests) is:

| Condition | Current typed behavior | Required property / note |
|---|---|---|
| No hardened signer configured, signer invalid, or console transport not wired | `503 CONSOLE_ROUTE_UNAVAILABLE` on managed route | Never issue a legacy/direct URL or dial `:8444` as substitute; do not create socket/fallback |
| Node lacks `console.rpc-v1`, removed node, VM has no owning node, node path mismatch, node unreachable/backend unavailable, old agent `Unimplemented`, agent reports `CONSOLE_UNAVAILABLE`, unknown transport failure | `503 CONSOLE_ROUTE_UNAVAILABLE` (path mismatch/removed/unavailable as mapped) | Never fall back to local file read, `:8444`, legacy HS256, or another node |
| Invalid/expired/replayed/wrong-audience/subject ticket | `401` typed `CONSOLE_TICKET_INVALID` / `CONSOLE_TICKET_REPLAYED` | Refuse before PTY/boot-log IO; no content or path leakage; audit content-free |
| Cross-node ticket / node binding mismatch / boot-log path refusal | `403` typed `CONSOLE_NODE_MISMATCH` / `CONSOLE_BOOT_LOG_REFUSED` | Never route to another node or read CP-local file |
| Transport authorization refused (`Unauthorized`/`AccessDenied` from node credential/cert checks) | Current transport map: `403 CONSOLE_ROUTE_UNAVAILABLE` (scope/authorization refusal) | Must fail closed without fallback; maintainers should confirm whether to preserve `403` or normalize to typed `503` contract |
| Rate limit / replay set full / capacity exceeded | `429` typed `CONSOLE_RATE_LIMITED` / `CONSOLE_REPLAY_SET_FULL` / `CONSOLE_CAPACITY_EXCEEDED` | Bounded fail-closed admission, no unbounded queueing |
| Invalid vm_id/argument/stream protocol | `400` typed `CONSOLE_INVALID_VM_ID` / `CONSOLE_INVALID_ARGUMENT` / `CONSOLE_STREAM_PROTOCOL` | Validate ids before auth/IO; no path input accepted |
| VM unavailable / agent reports VM not found | `404` `CONSOLE_VM_UNAVAILABLE` or mapped `503 CONSOLE_ROUTE_UNAVAILABLE` for agent-reported missing VM | Record exact contract; no cross-node retry or local fallback |

**Recommended (proposed, unapproved):** preserve the current typed mapping
until maintainers decide whether authorization refusals should be normalized to
`503 CONSOLE_ROUTE_UNAVAILABLE`; in all cases preserve the invariant that no
success/upgrade occurs without a valid hardened ticket, node-bound authorization,
and healthy route, and that error responses never contain tickets, secrets,
console frames, boot-log content, or host paths. Add/adjust contract tests for
each refusal class and both interactive/boot-log audiences before any
enablement.

**Open decision:** exact error contract for authorization-refused vs
route-unavailable (403 vs 503), response body/message redaction, retry/audit
semantics, and whether any retry is allowed (recommended: no automatic retry
through a weaker path).

### 8. Nginx-free direct-CP serial-console limitation and options (`#1345`)

Current documentation/code states that the binary `[http_tls]` listener can
serve the WebUI/API and same-origin `/ws/vms/...` BFF bridge without nginx,
with nginx an optional proxy-only TLS edge; packages/quick-install use binary
TLS by default. However, no live nginx-free serial-console end-to-end proof
exists on the candidate, `#1345` remains open, and the older issue assumption
of a routable `:8444` is superseded by the no-new-port invariant. See the
companion [limitation proposal](../../plans/2026-12-30-1345-nginx-free-serial-console-limitation-proposal.md).

| Option | Meaning | Assessment |
|---|---|---|
| **A. Prove nginx-free direct-CP serial console** | Live candidate run with nginx absent/out of path: binary `[http_tls]` owns `:443`, WebUI/API/login/CSP/HSTS work, browser/CLI serial console + boot-log work through same-origin BFF WSS/POST, audit/metrics/no-secret/no-`:8444`/no-new-port proof captured | **Recommended first path**; resolves `#1345` only through evidence and approval |
| **B. Explicitly accept documented limitation** | Maintainers explicitly accept that managed serial console requires the nginx TLS edge (or a stated topology) while basic WebUI/API may be nginx-free; document truthful workaround and update acceptance criteria | Valid only through explicit maintainer/security disposition; does not close `#1345` in this prep slice; do not hide limitation or expose `:8444` |
| **C. Make nginx mandatory for all console and document direct binary unsupported** | Explicitly support only installed-edge console | Simpler claim honesty but reduces nginx-free product direction; requires maintainer decision and docs/claim changes |
| **D. Expose `:8444`/add port to avoid nginx** | Rejected workaround | Violates hard boundary and security constraint |

**Recommended (proposed, unapproved):** attempt Option A under a live lab slot;
if blocked by an environmental or product reason, record exact
candidate/command/logs and seek explicit maintainer disposition under Option B
or C. Never enable legacy direct mode, expose `:8444`, or add a port to rescue
the path. The precise proof obligations and truthful non-claims are in the
companion proposal document.

## Threat Model

### Assets and trust boundaries

- **Assets:** node private keys and managed certificate identities; CP CA
  private key; credential encryption key; fleet `jwt.secret`; console ticket
  signing private key(s); agent public verification key(s); browser sessions,
  user credentials, console tickets; VM console streams and boot-log content;
  control-plane DB/audit; node identity/credential store; nginx/binary TLS edge
  configuration and CSP.
- **Trust boundaries:** browser ↔ TLS edge/BFF; BFF ↔ CP store/audit; CP →
  agent mTLS/UDS `ConsoleService`; agent ↔ VM PTY/log; CP → joined node
  enrollment channel; operator/browser ↔ enrollment bundle/token; legacy
  loopback `/internal` route and nginx edge; CP-only signing key vs
  node-held public verify key.

### Threats, current mitigations, residual risk, and stop conditions

| Threat | Path / actor | Current mitigation | Residual risk / required action / stop condition |
|---|---|---|---|
| Joined node mints console tickets | Compromised compute node or operator on node | Under hardened trust the joined node holds only the public verification key with an EdDSA-only verifier; no node signing key; no `jwt.secret`; cross-node `node_id` binding; tests show node cannot forge accepted tickets | Any signing private key on a node, any accepted node-minted ticket, or HS256 acceptance when a hardened key is configured is a **stop condition**; keep CP-only signing invariant under all options; single-host legacy HS256 compatibility is not a joined-node trust mode |
| Ticket theft/replay | Stolen ticket from browser/header/memory/logs | 60 s TTL + 5 s leeway, required unique `jti`, expiry-aware fail-closed consumed set shared by `jti`, ticket only in `Sec-WebSocket-Protocol`, never URL | Replay set capacity under load fails closed; clock skew > leeway refuses; any accepted expired/replayed/wrong-node/wrong-audience/subject ticket is a **stop condition**; do not weaken leeway |
| Cross-node / path confusion | Ticket for node A used on node B or forged path `node_id` | BFF validates ticket claims + resolves owning node from `live_vms` + requires agent capability; agent validates `node_id` claim equals local identity; no fallback to `:8444`; per-node mTLS credential/UDS identity | Any cross-node acceptance or routing to wrong node/local file is a **stop condition**; test both attach and boot-log |
| CP signing-key compromise | CP host/filesystem/process compromise | CP-only key; Ed25519; short ticket TTL; mTLS/per-node credential still required to reach agent; agents public-only | Option A blast radius is all nodes; Option B narrows per-node key exposure; rotate/replace keys and restart both sides; any `jwt.secret`/private-key leakage or rollback to HS256 is a **stop condition** |
| Compromised CP host/DB | CP compromise or bad backup/export | Token-only path has no CP node private keys; credential store mode-protected; `jwt.secret` not distributed; audit content-free | Option B bootstrap private key exception expands exposure; remove/retire; scanning for private keys/PEM/`jwt.secret` in CP DB/files/logs/evidence is mandatory |
| Malicious/misconfigured edge/nginx/browser | Misconfigured proxy, CSP override, remote `/internal` exposure | nginx proxy-only with `/internal/` `404`; binary owns CSP/CSP hashes, no unsafe-inline; ticket not in URL/logs; no per-node 8444 map; `/ws/vms` forwarded unchanged to BFF | Edge config drift/CSP override/missing 404 is a **stop condition**; direct binary must still refuse non-loopback `/internal` and never leak secrets; do not claim nginx-free without live proof |
| Browser/enrollment secret leakage | Option B bundle/token in URL/storage/console/download/shell history/argv/clipboard | No-store headers, one-time display, explicit discard/revocation, no URL/storage/console/toasts; prompt-only token via env/stdin/file; CA fingerprint pinning; checksum | Browser download persistence, clipboard, extensions/screen capture, shell history/argv remain operator risks; any secret/token/private key in logs/URLs/audit/metrics/errors/evidence/browser storage is a **stop condition** |
| Legacy bootstrap misuse | Remote `/internal/bootstrap-token` through edge/proxy; script/offline SQLite seeding; long-lived unmarked certs | Loopback-only handler; nginx `/internal/` `404`; online WebUI/CLI flows never use route; bootstrap class/serial retirement; short TTL; unmarked-cert policy gate | If edge reaches handler, WebUI/one-liner uses it, disabled/sunset switch fails to fail closed, or unmarked cert policy denies managed certs: **stop condition**; legacy path must never rescue qualification |
| Shared `jwt.secret` exposure | Copy into join bundle/config, auto-materialize on node, log/DB leak | Online join excludes it and joined nodes do not materialize it; legacy manual path out-of-band only | Any `/etc/chv/jwt.secret`/`jwt_secret` on joined node, value in bundle/DB/log/audit/evidence, or automatic derivation is a **stop condition**; never use it to enable console |
| Port/plaintext exposure | Non-loopback `console_bind`, nginx map to `IP:8444`, new node port | Loopback default `127.0.0.1:8444`; managed path uses existing mTLS `:9443`/UDS; legacy default-off; no new port | Non-loopback 8444, reachable 8444 from another host, new listener, or legacy enabled to pass is a **stop condition**; preserve firewall/ss proof |
| Key rotation/rollback mismatch | Mixed CP/agent keys, missing/wrong key material, old agent | Hardened verifier rejects wrong/legacy key; missing keys fail closed `503`/`CONSOLE_UNAVAILABLE`; CP-hardened/agent-legacy forward mismatch rejects typed `401 CONSOLE_TICKET_INVALID`; CP-legacy/hardened-agent managed route fails closed at the BFF with `503 CONSOLE_ROUTE_UNAVAILABLE` (legacy-direct opt-in gets plain HTTP `401`); single-host legacy exception advertised without hardened trust; no online overlap currently | Mixed-key cutover outage expected; HS256/legacy fallback acceptance, silent fallback, or stale pooled channel use is a **stop condition**; rotation/revocation/reboot require 3-node lab evidence |
| Boot-log path/content abuse | Path-like `vm_id`, traversal/symlink, oversized log | Shared id validation; agent resolves under runtime dir; symlink/non-regular/path escape refused; 256 KiB/500 line caps with truncation metadata; owner check in BFF; agent ticket claims | Any CP-local read, path traversal, symlink follow, content in logs/audit/metrics, or unbounded response is a **stop condition**; keep test matrix current |
| Resource exhaustion/backpressure | Slow consumer, output flood, ticket replay-set pressure, concurrent attaches | Bounded channels/frames (64 KiB), per-VM rate limit, per-user/node caps, idle timeout, fail-closed replay capacity, lossy live lag with scrollback reconnect | Unbounded buffering/OOM or accepting evicted replay entries is a **stop condition**; keep typed 429/close behavior and qualification matrix |
| Joined-node silent enablement | Auto-provisioned keys, implicit verify-key enablement, copied config | Default-off, no key auto-generation in installers, no `jwt.secret`, explicit typed refusal when missing | Any capability/default/gate/token change without separate approval, auto-enable on join, or `/etc/chv/jwt.secret` creation is a **stop condition**; keep `[CODE-SUPPORTED, UNQUALIFIED]` truthful |
| False nginx-free/qualification claim | Docs/PR/evidence overclaim from code or container smoke | Unqualified labels; separate evidence/approval gates; companion limitation proposal | Claiming nginx-free serial console without live proof or explicit acceptance is a **stop condition**; unit tests/package smoke are not live qualification |

## Stop Conditions

Any of the following stops the work and prevents a pass claim:

- Any secret, token, private key PEM/value, `jwt.secret`, or console ticket
  appears in logs, URLs, audit, metrics, error bodies, DB exports, browser
  storage/history, or evidence; or any signing private key / `jwt.secret`
  exists on a joined node.
- A joined node receives `jwt.secret` or materializes `/etc/chv/jwt.secret` /
  `/etc/chv/jwt_secret`; the CP mints/stores/receives node private keys on the
  token-only path; or the CP CA private key/credential key appears in a bundle
  or node filesystem.
- A node can mint a ticket accepted by any node; acceptance occurs for
  expired, replayed, wrong-audience, wrong-subject, or cross-node tickets; or
  HS256/shared-secret/legacy fallback is accepted when a hardened key is
  configured.
- `:8444` is non-loopback, reachable from another host/segment, or a new node
  port/listener appears; legacy direct mode, per-node `IP:8444` map entries, or
  `?proxied=false` is enabled to make a test or qualification pass.
- `/internal/bootstrap-token` is reachable through the edge, used by WebUI or
  a one-liner, or a legacy seed/disable path writes secrets or fails open when
  disabled; edge stops returning `404` for `/internal/`.
- Missing/mismatched/untrusted keys, old agents, unreachable nodes, or removed
  nodes return success or fall back to a weaker path instead of typed
  fail-closed refusal (`503 CONSOLE_ROUTE_UNAVAILABLE` where applicable,
  typed `401 CONSOLE_TICKET_INVALID` for the CP-hardened/agent-legacy forward
  mismatch, or plain HTTP `401` on the explicit legacy-direct opt-in path for
  a reverse mismatch).
- Any capability token, advertisement, default, enablement gate, proto,
  migration, release status, support-matrix row, pin, or claim is changed
  without separate explicit approval and evidence; any issue is marked
  approved/closed without required disposition/evidence.
- Live qualification/test harness is patched to turn a failure into a pass, or
  any boundary/security requirement in this ADR or ADR-029 is weakened.

## Open Maintainer/Security Decisions (None Approved)

Each item below is **OPEN — not approved**. Approval must be explicit,
separately recorded, and followed by implementation and qualification work.

1. **D1 — Per-node trust target:** choose Option A (single CP key),
   Option B (per-node CP-only keys), or Option C (root+delegated keys);
   decide node-key storage, distribution, and compatibility baseline.
2. **D2 — Ticket schema:** decide `kid` placement/requirement, whether
   node-scoped audiences are added, exact claims/lifetime/leeway/replay-set
   semantics, and cross-audience `jti` behavior.
3. **D3 — Rotation/revocation:** decide no-overlap vs bounded dual-key overlap;
   per-node verification key removal/revocation propagation; CP key compromise
   drill procedure; rollback behavior and typed errors.
4. **D4 — Joined-node enablement:** decide whether `console_enabled = false`
   is permanent or may transition only via explicit per-node/global gate after
   trust qualification; decide exact config/capability mechanism and whether
   it also gates hardened RPCs; confirm no `jwt.secret` invariant.
5. **D5 — WebUI CSR migration:** approve token-only WebUI default, dual-mode
   compatibility window and sunset/version gate, Option B retirement path,
   browser UX/secret-handling requirements, and CSR/claim semantics.
6. **D6 — Legacy bootstrap retirement:** approve bounded compatibility
   window/date, sunset/disable switch behavior, route `404`/non-loopback
   refusal/no-secret invariants, script deprecation/removal, unmarked-cert
   policy and `CHV_STRICT_NODE_CERT_CLASS` cutoff.
7. **D7 — `jwt.secret` / CP-minted node keys:** confirm the no-distribution
   invariant as permanent for online join and decide the explicit legacy
   manual exception/deprecation of `--jwt-secret-file`.
8. **D8 — Listener boundary:** confirm no `:8444`/new node port permanently,
   `console_bind` loopback default, mTLS `:9443`/UDS only, and whether/when
   the legacy loopback listener is retired; reject legacy direct rescue.
9. **D9 — Error contract:** decide whether authorization-refused transport
   errors remain `403 CONSOLE_ROUTE_UNAVAILABLE` or normalize to `503`, exact
   typed codes/bodies/redaction, and retry semantics (recommend no weaker
   fallback retry).
10. **D10 — `#1345` nginx-free disposition:** choose live nginx-free proof
    (Option A) or explicit limitation acceptance/scope (Option B/C); require
    companion proposal evidence/truthful non-claims; never use `:8444`/new port.
11. **D11 — Qualification/claim:** define required 3-node nested-KVM evidence
    (join, rotation, revocation, reboot, console trust), independent
    security/authz review, and separate enablement/claim/closure approval; keep
    multi-host and relay `[CODE-SUPPORTED, UNQUALIFIED]` and default-off until
    then.

## Compatibility, Migration, Rollback, and Required Evidence

- This ADR changes no code, proto, generated Rust, migration, default, token,
  advertisement, installer behavior, or key provisioning. Any implementation
  must be additive and independently reviewable, preserve single-host
  behavior/defaults, keep legacy direct mode default-off, and avoid edited
  historical migrations/fixtures or offline SQLite writes against a running
  control plane.
- Future implementation slices must provide: config/key lifecycle and
  compatibility adapter details; additive schema/proto only if needed;
  migration/rollback/upgrade notes; old-agent/mixed-version typed refusals;
  no HS256/`:8444`/CP-local fallback tests; secret/no-`jwt.secret`/no-CP-node-key
  scans; and documentation/runbook updates truthful about claim tiers.
- Required non-lab tests/threat-model coverage: CP never holds node private
  keys on token-only path; node cannot mint accepted tickets; cross-node/
  audience/subject/expiry/jti/replay/missing-key/wrong-key/mismatch/revocation/
  rotation/rollback refusals; boot-log path traversal/symlink/cap; authz/CSRF/
  no-store/rate limits; listener/firewall proof; content-free audit/metrics;
  and the `#1345` nginx-free proof definition.
- Required live evidence (later, under exclusive lab slot and claim gates, in
  a new `docs/evidence/` document): 3-node nested-KVM run covering join,
  rotation, revocation, reboot, console trust, no-`:8444`/no-new-port scans,
  and preserved failures. Passing unit/integration/package tests are pre-work,
  not live qualification or approval.

## Explicit Non-Claims

- This ADR is **proposal and threat-model preparation only**; it is not
  accepted, implemented, approved, enabled, or qualified.
- It does **not** change or approve production behavior, proto/generated Rust,
  migrations, capability tokens, advertisements, default-off gates, installer
  defaults, keys, release status, support-matrix rows, pins, enablement, or
  issue closure; `#1350`, `#1348`, `#1345`, and `#1246` statuses are unchanged.
- No live lab/KVM/host-mutating command was run. No claim in this document is
  evidence of qualification or maintenance approval; all recommendations are
  open decisions for explicit disposition.
- Managed console/boot-log remains `[CODE-SUPPORTED, UNQUALIFIED]`, default-off,
  with manual keys; missing keys fail closed. Joined-node console remains
  unavailable until per-node trust is implemented, tested, and separately
  approved; multi-host remains `[CODE-SUPPORTED, UNQUALIFIED]`; nginx-free
  serial-console proof or limitation acceptance remains open.

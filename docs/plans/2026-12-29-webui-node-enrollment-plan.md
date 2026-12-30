# Node Enrollment: WebUI "Add host" and CLI One-Liner Compute-Node Join — Analysis and Implementation Plan

Status: proposed plan (analysis only; no implementation in this change).
Revised 2026-12-29 after architecture, security, and delivery review; the
blocking corrections are integrated below and summarized in §12.
Date: 2026-12-29
Tracking issue: #1350
Scope: WebUI/BFF, CLI/one-liner node join, control-plane enrollment service/store, node join UX, installer
Governing decisions: ADR-002, ADR-029, ADR-030, ADR-043, ADR-044, ADR-051, ADR-056
Contracts: `docs/specs/contracts/chv-cluster-api-v1.md`, `proto/webui/webui-bff.proto`,
`proto/controlplane/control-plane-node.proto`

---

## 1. Executive summary

Today a host can only be added by a manual, control-plane-host-side procedure:
mint a bootstrap client certificate with `node-ca.key`, mint a one-time token,
stop the control plane to insert the token hash into SQLite, copy several files
(including the control plane's fleet-wide `jwt.secret`) to the new host, and run
`install.sh --role=node` with many flags. The WebUI has a Hosts list and detail
page, but no real add-host flow; `POST /v1/nodes/enroll` only clears a stale
agent cache and the UI wrapper has no caller.

The recommended near-term design is a **one-time, short-lived, node-bound
enrollment invitation** created from the WebUI:

1. An admin opens **Add host** on `/nodes`, supplies a validated `node_id` (and
   optionally an expected management address), and requests an invitation.
2. The control plane mints a short-lived bootstrap client identity and a
   single-use token in one transaction, and returns a **one-time join bundle**
   plus a copyable install command. The secret is shown/downloaded exactly once
   and never stored in plaintext or re-retrievable.
3. The operator runs `install.sh --role=node --join-bundle <file>` on the new
   host. The installer validates the bundle, installs the same node config and
   files as today, and starts the services. The agent enrolls with the existing
   mTLS + token `EnrollNode` protocol.
4. The WebUI shows pending invitations separately from enrolled hosts and
   automatically refreshes when the invitation is consumed. The new host then
   appears in the normal Hosts list/detail/lifecycle surfaces.

In addition, the CLI must provide a very simple compute-node onboarding path
using a **shared join token** generated on the first/control-plane host: an
admin runs `chvctl node join-token create ...`, which prints the token once plus
a copyable one-liner; on a fresh host the one-liner downloads/verifies and
installs the CHV release as a compute node (`--role=node`) and enrolls with that
token. This CLI path uses **token-only, server-authenticated CSR enrollment
(Option C)**: the node generates its own keypair, submits a CSR plus the join
token over verified CP TLS, and receives managed node certificates; no bootstrap
private key or join bundle is distributed. The shared join token is a dedicated
revocable enrollment credential — never `jwt.secret` and never a steady-state
node credential. WebUI invitations and CLI shared tokens share token storage,
validation, audit, and certificate-class/serial rules.

For the WebUI flow, the near-term delivery keeps the existing mTLS + token
protocol (Option B, lower risk and compatible with current agents/installers).
The CLI shared-token one-liner uses token-only CSR immediately because it
naturally avoids shipping a private key in a bundle; the WebUI flow migrates to
the same CSR path and per-node console trust in the follow-up phase (Option C).
The token-only CSR design mirrors the existing guest monitoring agent claim
flow.

**Zero-interruption requirement (blocking).** Adding a host is an online
runtime action against an already-upgraded control plane. It MUST NOT stop,
restart, reload, rewrite config for, or otherwise interrupt the control plane,
existing agents, `chv-stord`, `chv-nwd`, nginx, or any running VM / in-flight
operation. Delivering the new schema, routes, and certificate-class policy is a
separate planned control-plane release upgrade (SQLite migrations run at
startup; see §3.5 and §7 Phase 0.5); that upgrade restart is not part of the
add-host operation. The add-host path must never use `chv_sqlite_offline`,
direct SQLite writes, `install.sh --role=control-plane`, or request-time/lazy
migrations. Joining a host that already runs CHV services must fail in
preflight, not convert or stop it.

Before exposing this through the WebUI, two existing security/credential gaps
must be closed:

- **Bootstrap certificates are trusted as node identities for their full
  lifetime.** They are signed by the node CA with `CN=node_id` and are not
  tracked or denied after enrollment (the mint script defaults to 30 days). The
  plan adds a bootstrap marker and server-side rejection on steady-state RPCs,
  shortens their lifetime to the invitation TTL, and retires their serial at
  enrollment.
- **The join bundle must not carry the fleet-wide `jwt.secret`.** Node role
  install currently requires it for legacy/shared console and agent-auth
  compatibility. A WebUI-issued bundle that contains it would hand every new
  host the control plane's session/console signing secret. The bundle must
  exclude it; either the installer explicitly accepts a separate legacy secret
  for console-only deployments, or per-node console trust (ADR-029 §6.1) is
  implemented before claiming console support for WebUI-joined nodes.

---

## 2. Current state (verified in the repository)

### 2.1 What works today

- **Enrollment protocol** (`proto/controlplane/control-plane-node.proto`,
  `crates/chv-controlplane-service/src/enrollment.rs`,
  `crates/chv-controlplane-store/src/enrollment.rs`):
  - `EnrollmentService.EnrollNode` is authenticated by a one-time bootstrap
    token *and* an mTLS client certificate from the node CA whose
    `CN`/first DNS SAN equals the asserted `node_id`.
  - `commit_enrollment` atomically consumes the token, upserts the node,
    inventory, versions, optional fabric/VTEP identity, issues the per-node
    agent credential (`#1054`), records migration TLS metadata, and writes the
    audit outbox row.
  - A successful response carries the managed node-client and node-server
    certificates, the node CA, the per-node credential, and migration TLS
    material. Node and migration private keys stay on the node after
    issuance (migration uses node-generated CSRs).
- **Token store** (`cmd/chv-controlplane/migrations/0003_bootstrap_tokens.sql`,
  `0090_bootstrap_token_consumer.sql`,
  `crates/chv-controlplane-store/src/bootstrap_tokens.rs`):
  - Stores only SHA-256 hashes; supports one-time-use and expiry; records
    `consumed_by_node_id`.
  - There is no intended-node binding, admin creation API, listing,
    cancellation, or revocation surface. There *is* a loopback-only,
    unauthenticated `POST /internal/bootstrap-token` seed route
    (`crates/chv-controlplane-service/src/api/bootstrap.rs`) used by
    `install.sh`; it does not bind an intended node, is not an admin/WebUI API,
    and must not be exposed or reused for enrollment invitations. The legacy
    runbook path still uses direct SQLite insertion with the control plane
    stopped (#669 WAL reason); that path must not appear in the WebUI/join flow.
- **Node role install** (`scripts/install.sh`):
  - `--role=node` requires `--control-plane-url`, `--node-id`,
    `--advertise-addr`, bootstrap certificate/key, CP server CA, CP client CA,
    bootstrap token, and the shared `jwt.secret`.
  - Validates/stages inputs before service changes and writes `agent.toml` plus
    `/etc/chv/bootstrap.token`.
  - Supports role install only; there is no join-bundle or enrollment-code
    input.
- **WebUI/BFF**:
  - Hosts list and detail pages exist; detail page supports lifecycle actions
    through `mutateNode` + `mutateWithRefresh`.
  - The Hosts empty state explicitly says new hosts must be enrolled via the
    control-plane CLI (`ui/src/routes/nodes/+page.svelte`).
  - `POST /v1/nodes/enroll` (`crates/chv-webui-bff/src/handlers/nodes.rs`) is a
    legacy recovery helper that removes `/var/lib/chv/cache/agent-cache.json`
    and reports whether any bootstrap token exists. It does not create or
    enroll anything. `ui/src/lib/bff/nodes.ts` already comments that it has no
    page caller.
  - Admin-only mutations follow `require_admin`, audited `AuditTicket` /
    outbox adoption, typed `{code,message}` errors, and no-store/no-secret
    logging rules.
  - The guest monitoring agent flow
    (`crates/chv-controlplane-service/src/monitoring_agent.rs`,
    `api/agent_admin.rs`, `ui/src/lib/components/monitoring/GuestAgentEnrollDialog.svelte`)
    is a good in-repo precedent: hashed single-use expiring claim, one-time
    display, node/guest-generated keypair + CSR, typed disabled state.
- **Topology constraints**:
  - Multi-host is enabled only by `deployment.topology = "multi-host"`.
  - Multi-host operation is code-supported but **unqualified**; the supported
    product envelope remains single-host. This plan must not claim
    qualification; it should add explicit lab/evidence work.

### 2.2 Gaps that make adding a node hard or unsafe

| Gap | Impact |
|---|---|
| No admin API/UI to create a node-bound enrollment token or bootstrap credential | Operators need localhost/root access on the CP; legacy runbook inserts tokens offline with the CP stopped, interrupting the cluster |
| Node-role reinstall path stops services and deletes network state | Reusing `install.sh --role=node` for join could stop an existing host's CHV services; join needs a fresh-host-only preflight before any stop/wipe |
| No join bundle/command | Requires copying 5–7 files from the CP to the node, with path/mode/CN mistakes |
| No invitation lifecycle/visibility | Expired, consumed, cancelled, or wrong-node attempts are invisible; failures are hard to diagnose |
| Token is not bound to an intended node | A leaked token can be redeemed by any node CA credential for a different node |
| Bootstrap cert is a normal long-lived node cert | A stolen bootstrap key remains a usable node identity until expiry |
| Shared `jwt.secret` is handed to every node | One node compromise exposes the fleet-wide user/console signing secret |
| Installer requires manual multi-flag setup | High error rate; no single validated onboarding artifact |
| `POST /v1/nodes/enroll` semantics are misleading | Operators may think it enrolls a node when it only clears a cache |
| No single-host/multi-host capability gate in UI | UI would advertise actions that cannot work on all-in-one installs |
| No simple CLI/one-liner compute-node onboarding | Operators must manually copy files/flags; no shared join token from the first server; no single command to download/install as a compute node and enroll |

---

## 3. Requirements

### 3.1 Functional

- Admin can create an enrollment invitation for a chosen `node_id` from the
  Hosts page (and via BFF/CLI for headless use).
- Invitation returns a one-time join artifact containing everything needed for
  node-side enrollment except binaries/release packages and explicit
  deploy-specific inputs (e.g. management IP if not supplied).
- Invitation is single-use, short-lived, node-id-bound, cancellable, and
  automatically expires; expired/cancelled/utilized states are visible.
- Node-side flow is one validated file/command (`install.sh --role=node
  --join-bundle ...` or equivalent helper), with no CP stop/restart and no
  editing of `controlplane.toml` or SQLite.
- When the node enrolls, the Hosts page updates to show the real node row; a
  pending invitation is not shown as an enrolled/schedulable node.
- Typed, operator-actionable errors for every refusal (expired, already used,
  cancelled, wrong node identity, removed/tombstoned node id, duplicate
  pending invitation, node CA unavailable, topology not multi-host, invalid
  advertise address, etc.).
- Admin/operator role semantics and full audit trail for invite creation,
  cancellation, consumption, and refusals.
- CLI on the first/control-plane host can mint, list, and revoke a **shared join
  token** (one-time display, bounded TTL and max uses, optional node-id binding)
  and print a copyable one-liner plus CP URL/CA fingerprint. The token is
  dedicated to enrollment and is never `jwt.secret` or a steady-state credential.
- On a fresh host, the one-liner downloads/verifies the CHV release and
  installer, installs the compute-node role, generates the node keypair locally,
  and enrolls with the shared token via token-only CSR over server-authenticated
  TLS. It must produce the same enrolled node/visibility as the WebUI flow and
  never require shared `jwt.secret` or CP/bundle file copying.
- Both paths are online: no CP restart, migration, offline SQLite, or existing
  service interruption. The CLI/one-liner touches only the new host.

### 3.2 Security / best practice requirements

- No CA private key ever leaves the control plane.
- No plaintext token or private key is stored in SQLite, logs, audit rows,
  events, browser storage, URLs, or query strings. Tokens are stored as SHA-256
  hashes; bootstrap private keys exist only in the one-time response/bundle.
- One-time response must use `Cache-Control: no-store` / `Pragma: no-cache` and
  never be re-fetchable; losing it requires cancel + reissue.
- Invitation TTL bounded and short (proposal: default 15–30 min, max 60 min;
  bootstrap certificate lifetime matched to TTL + small clock skew).
- Invitation and token bound to the intended `node_id`; token consumption must
  verify `intended_node_id == consuming node id` for every token kind and check
  revocation/unexpired/pending state.
- Bootstrap credential must be usable only for enrollment, not steady-state
  node RPCs, and retired synchronously/durably at enrollment and cancellation
  (see §5.6).
- Join bundle must not contain the fleet-wide `jwt.secret` or any other shared
  control-plane secret. Node-side verification must pin the control-plane
  server CA via an out-of-band-confirmed fingerprint, verify the CP server
  chain/SAN/EKU/time and bootstrap certificate class/chain, and reject an
  invalid/expired/mismatched bundle before changing host state.
- No unauthenticated `curl | bash` bootstrap path. The one-liner must verify
  the CP TLS identity (system trust or pinned CA fingerprint) and release
  installer/package signature/checksum from a trusted source before execution;
  the bundle/one-liner is not itself a release signature.
- Shared CLI join token: admin-only creation/listing/revocation; high entropy
  (>=256-bit) stored only as SHA-256 hash; shown once; bounded TTL and max uses;
  optional intended-node binding; reusable only until max uses/expiry/revocation;
  rate-limited; enrollment-only (never accepted as mTLS/steady-state auth); no
  use consumed on failed/refused enrollment; revoking/expiring it does not
  revoke already-issued managed node certificates. Token passed via
  env/stdin/token-file (never URL, logs, audit, or preferably argv/history);
  redacted in process-error output.
- Token-only CSR join: private key generated on the node and never sent to CP;
  CP returns only signed managed certs/chains/public CA material + per-node
  credential; no bootstrap cert/key or `jwt.secret` is minted or distributed.
- Admin-only issuance/cancellation; read-only listing may be viewer/operator
  visible if non-secret. Rate-limit invitation/join-token creation and cap
  pending invitations and join-token uses per node/cluster.
- High-risk change classification applies (mTLS/authz, credentials, schema,
  lifecycle authority): PR must disclose risk and link tests/evidence.

### 3.3 UX requirements

- Primary label follows the existing product vocabulary: **Hosts** / **Add
  host** (while API/resource ids remain `node_id`).
- Wizard is progressive: identity → one-time bundle/command → wait/verify.
  Show node-id immutability, expiry countdown, and exact next command.
- Secret is visibly marked "shown once — save/download now"; closing/dismissing
  discards it from component state. Do not put secrets in `localStorage`,
  `sessionStorage`, route params, or DOM after close.
- Pending invitations are visually separate from enrolled hosts; no fake node
  row appears in counts/placement/health until enrollment commits.
- On consumption, refresh Hosts inventory and link directly to the new host
  detail page. On expiry/cancellation, offer "create a new invitation".
- Works with keyboard/focus trap/aria-live status, consistent with existing
  `Modal` and `Button` primitives and design tokens.
- CLI UX: `chvctl node join-token create` prints token once, expiry/use limits,
  CP URL/CA fingerprint, and a copyable one-liner; `join-token list/revoke` are
  simple/scriptable with non-secret output. The one-liner prints clear
  progress/success/failure and a verification command; it never echoes the
  token or writes it to logs. `--join-token-env` / `--join-token-file` /
  `--join-token-stdin` are supported; `--help` explains the token's
  enrollment-only nature.

### 3.4 Non-goals (for this plan)

- Automatic discovery/PXE/cloud-init provisioning, SSH/Ansible orchestration,
  or control-plane HA/failover.
- Changing node removal, drain, placement, or lifecycle semantics.
- Reusing tombstoned node ids (still forbidden by ADR-030).
- Making multi-host operation "qualified"; that requires a separate lab gate.
- Replacing the Cloud Hypervisor/VMM packaging or `jwt.secret` console trust
  in the first slice (tracked as hardened follow-up/decision).
- Performing a control-plane schema/binary upgrade or SQLite migration as part
  of adding a host. That is a separate planned release operation (§7 Phase 0.5).

### 3.5 Zero-interruption and availability invariants (blocking acceptance)

These are hard requirements for the add-host feature, not best-effort goals.
"Add host" covers invitation create/list/cancel/get and node enrollment; the
node-side join touches only the new host.

1. **No existing-service mutation.** During invitation create/cancel and
   `EnrollNode`, no existing control-plane, agent, `chv-stord`, `chv-nwd`, or
   nginx process may be stopped, restarted, reloaded, signalled, reconfigured,
   or have its files/certificates rewritten. Existing nodes must not receive a
   config change, coordinator reload, or certificate rotation because a new
   host joined.
2. **No restart as an implementation shortcut.** No `systemctl
   stop/restart/reload`, `daemon-reload`, nginx reload, process kill, or
   `chv_sqlite_offline` call may occur on any existing host as part of the flow.
   Do not add a per-node nginx entry or reload to make the new node reachable;
   remote console/dispatch routing must use existing dynamic/BFF/agent paths.
3. **Separate feature rollout from add-host.** Schema migration `0117`, new
   routes, and certificate-class enforcement arrive in a planned control-plane
   binary/database upgrade (CP restart is expected once for that release; old
   and new passive/active peers must follow the documented rollout order).
   After that upgrade, adding a host requires no CP restart, no migration, and
   no code deployment. Add-host APIs must not run migrations lazily.
4. **No write-lock or key-signing stalls.** Mint bootstrap key/cert and prepare
   credentials *before* opening the short SQL-only `BEGIN IMMEDIATE`
   transaction; never hold a SQLite write transaction while generating keys,
   signing certificates, hashing large inputs, or doing network I/O. Keep
   invitation/enrollment transactions bounded so unrelated VM/node writes are
   not stalled past the busy timeout.
5. **No collateral credential denial.** Bootstrap serials must be allocated
   against the unified issued-serial + revocation + pending-invitation set with
   collision retry. Retiring a bootstrap serial must never deny a live managed
   node certificate, and inserting a revocation row must not alter any other
   node's auth state.
6. **No active-node clobbering.** Creating an invitation for, or enrolling into,
   an existing active node id with `intent_kind = new` must be refused
   atomically inside the enrollment transaction before consuming the token or
   upserting the node. Current `upsert_node_on` overwrites an active node and
   only rejects tombstones. Re-enrollment is a separate explicit, guarded
   workflow; removed/tombstoned ids are always refused (ADR-030 §3/§7).
7. **No quorum/availability regression.** ADR-030 currently designs voting
   membership and quorum (not yet implemented in this tree), including
   "enrollment refused when quorum is not met" and voting default true. Adding a
   voting node must not increase the quorum denominator before the node is
   active/reachable (for example 1→2 or 3→4 voters could otherwise lose
   quorum). The invitation/enrollment design must stage admission so a joining
   node is non-voting (or not counted) until it reports healthy, or otherwise
   prove quorum is unchanged during the join; document this in the ADR amendment.
8. **Fresh-node-only join.** The join path must refuse before any stop/wipe/
   network change if the target already runs `chv-controlplane`, `chv-agent`,
   `chv-stord`, or `chv-nwd`, has an existing CHV database/identity, or has
   running workloads. It must not call the existing
   `prepare_role_reinstall` teardown/stop/network-delete path. Only explicit
   decommission/wipe may replace an existing host, and that is outside add-host.
9. **No fleet-shared secret distribution.** Do not put `jwt.secret` in the
   bundle or copy it to a joined node. Define the node config so a joined node
   starts without deriving/auto-materializing `/etc/chv/jwt_secret`; console is
   explicitly unavailable until per-node console trust exists, unless the
   operator supplies a separate explicit legacy opt-in outside the bundle.
10. **Observable proof.** Tests and nested-KVM lab evidence must assert unchanged
    PIDs/start times/`NRestarts` for existing services, continuous API/health/
    console probes during invite/enroll, an in-flight VM operation unaffected,
    no existing-node config/cert changes, and no nginx reload. Process-restart
    absence is not inferred only from successful enrollment.

---

## 4. Options considered

### Option A — UI wrapper that prints CLI commands only

Create tokens/credentials through a small API, but still make the operator
copy files manually. Lowest backend effort, but does not meet "easy to add
nodes", leaves error-prone copying and the shared-secret problem intact.
Not recommended as the end state; only acceptable as an interim CLI bridge.

### Option B — Invitation + one-time join bundle on existing protocol (recommended first delivery)

Control plane owns certificate issuance and token storage; BFF exposes
admin-only invitation endpoints; UI manages invitations and downloads a
self-contained bundle; installer consumes the bundle and reuses the existing
verified role-install path. Keeps the agent protocol and existing `EnrollNode`
behavior intact, works without stopping the CP, and can be delivered in
reviewable slices behind tests. Requires careful secret handling, bootstrap
cert retirement, and excluding `jwt.secret`.

### Option C — Token-only CSR bootstrap protocol (required for CLI shared-token one-liner; best long-term practice)

Model node enrollment on the guest agent flow: the control plane presents its
server certificate; the node trusts the pinned CP CA/fingerprint; the node
presents a short-lived/revocable enrollment token (single-use invitation or
shared join token) plus its own keypair/CSR; the CP verifies the token over
server-authenticated TLS, signs the node identities, and returns them. No
bootstrap client certificate or private key ever leaves/arrives from the CP,
and steady-state identity is minted from a node-held key. Requires a new
gRPC/HTTPS enrollment path/listener with explicit unauthenticated first-contact
token auth, protocol compatibility window, and security review. This is the
required mechanism for the CLI shared-token one-liner and the ideal WebUI end
state after Option B.

### Option D — Agent-pulls configuration / auto-discovery

Agent polls a control plane endpoint with a short join code, or discovers the
CP via mDNS/cloud metadata. Good for zero-touch fleets and should be layered on
Option C (e.g. `chv-node join <short-code>`), but introduces trust-on-first-use,
discovery, and network exposure questions; not necessary for the first WebUI
delivery.

### Recommendation

Implement **Option B now for the WebUI bundle flow**, explicitly designed so
Option C can replace the credential delivery layer without changing the
invitation resource or UI: `node_enrollment_invitations` stores the invitation
state and metadata; the bootstrap credential fields are an implementation detail
of the current enrollment mode. Design the join bundle schema and node-side
command around a versioned format so a future CSR join code can be added
without breaking the installer.

Implement **Option C now for the CLI shared-token one-liner** (required): the
first server issues a dedicated shared join token, and the node runs a verified
download/install one-liner that generates its keypair and enrolls via token-only
CSR. This shares the same token validation/store/audit/capability rules and
avoids distributing bootstrap private keys or `jwt.secret`. Promote Option C for
the WebUI flow (plus per-node console trust) to the follow-up ADR/phase.

---

## 5. Target design (Option B)

### 5.1 Domain model

Introduce an **enrollment invitation**, not a placeholder node row. A node is
still only present after `EnrollNode` commits (ADR-030 §3 rule: node not in
cluster until enrollment succeeds). Invitation state:

| State | Meaning | Derivation/transition |
|---|---|---|
| `pending` | Issued, unconsumed, unexpired, not cancelled | Created atomically with token hash + bootstrap metadata |
| `consumed` | Enrollment committed | Set in the same `BEGIN IMMEDIATE` transaction as `commit_enrollment` |
| `expired` | `expires_at <= now` while pending | Persisted `status` CAS `pending -> expired` on sweep/before duplicate-create check; list/get also derives `expired` if the sweep has not run yet |
| `cancelled` | Admin revoked before consumption | Cancellation transaction marks token unusable and invitation cancelled |
| `failed`? | Do not persist attempts as an invitation state | Refusals are audited/observed; a failed attempt leaves pending usable or expired/consumed per rules |

Fields (store-level):

- `invitation_id` (UUID/ULID), `node_id` (validated immutable identity),
  `display_name` optional (operator hint; not identity),
  `expected_advertise_addr` (validated unicast IP literal; required in the
  first UI slice)
- `token_hash` unique, `bootstrap_certificate_serial` (unique, for retirement),
  `bootstrap_not_after`
- `status` (`pending`/`consumed`/`cancelled`/`expired`) with CAS transitions,
  `expires_at`, `created_at`, `created_by`
- `consumed_at`, `consumed_by_node_id` (should equal `node_id`), `cancelled_at`,
  `cancelled_by`, `cancel_reason`
- optional `cluster_id` binding when ADR-030 cluster identity is available
- `intent_kind`: `new` (default) or `reenroll` (future explicit re-enrollment;
  never used for removed/tombstoned node ids)

Also extend `bootstrap_tokens` or link the token row to the invitation:

- `intended_node_id` (nullable for legacy script-created rows; required for
  WebUI-created rows) checked in `validate_and_consume_on`;
- `revoked_at` (dedicated column, nullable for legacy rows) when an invitation
  is cancelled; effective token SQL requires `revoked_at IS NULL`;
- a distinct refusal variant for node mismatch (`ENROLLMENT_TOKEN_NODE_MISMATCH`)
  without leaking which node the token was intended for.

Additional schema/contract requirements from review:

- **Invitation uniqueness/expiry (decided).** A partial unique index cannot
  express `expires_at > now`; expired rows would block reissue unless handled.
  Use a persisted `status` column with CAS transitions (`pending ->
  consumed|cancelled|expired`) and an expiry CAS/sweep inside the create
  transaction before the duplicate check. Keep one active pending invitation
  per node; preserve consumed/cancelled rows for audit retention and prune only
  after the retention window.
- **Token SQL for every token kind.** Both one-time and reusable tokens must
  require `revoked_at IS NULL` and `intended_node_id IS NULL OR
  intended_node_id = $consuming_node_id` (current reusable-token path returns
  `Valid` early before any binding check). Add a read-only preflight that takes
  the consuming node id and invitation state; never consume/mint on a
  preflight refusal. Mismatch returns a typed refusal that does not disclose the
  intended node and leaves the token/invitation untouched.
- **Unified serial allocation.** Bootstrap certificates use the canonical CHV
  8-hex serial for newly issued credentials, checked against the unified issued
  serial history + revocations + pending invitations with bounded retry and a
  unique constraint (current 32-bit `gen_short_id` can collide). For legacy
  OpenSSL-minted bootstrap certificates, define a bounded canonical X.509
  serial representation (DER unsigned integer hex, no truncation/padding) or
  explicitly declare them non-retirable and require the legacy deprecation
  policy in §5.6. New issuance must never rely on truncating to 8 hex.
- **Transaction boundaries.** Mint the bootstrap key/certificate and prepare
  credentials before opening the write transaction; keep the transaction
  SQL-only and short. Add transaction-participating store helpers for invitation
  state, token consume/revoke, retirement-row insert, node upsert, and audit
  evidence; do not call public `revoke*` helpers that open their own
  `BEGIN IMMEDIATE` inside `commit_enrollment`. If minting succeeds but the
  insert/response fails, discard key material, never return it, and record
  any reserved serial for cleanup/retirement without holding secrets.
- **Active/tombstone guard inside the transaction.** `intent_kind = new` must
  reject existing active node ids and tombstones with a CAS/check in
  `commit_enrollment` before token consumption/upsert; do not rely on
  `upsert_node_on`, which overwrites active rows. Re-enrollment policy is an
  explicit later workflow; removed ids remain unconditionally refused.
- **Audit coupling.** Existing `commit_enrollment` accepts one
  `AuditOutboxInsert`. Define how invitation-consumption evidence is recorded
  atomically with the enrollment outbox (separate adopted row or a documented
  invitation field in the same enrollment audit payload); cancellation's
  audit ticket, token revocation, and invitation transition must commit in one
  transaction. Keep `AuditTicket` adoption/redaction tests.
- **Replay contract mismatch.** `docs/specs/contracts/chv-cluster-api-v1.md`
  §3.4 says same-identity token replay is idempotent, while current code
  refuses replay (and returning the original private keys would require storing
  them, which is forbidden). Resolve this explicitly in the contract: keep
  fail-closed refusal (recommended) and update the doc, or define an idempotent
  response that returns no secret material. Tests and docs must agree.

Atomic creation in one short `BEGIN IMMEDIATE` transaction after minting:
insert token hash + invitation row, produce response; never store plaintext
token or bootstrap private key. Atomic consumption in `commit_enrollment`:
validate token (including intended node, revocation, invitation state), consume
it, mark invitation consumed, retire the bootstrap serial, and reject
tombstoned/already-active node ids for `intent_kind = new` before any upsert.

**Shared CLI join tokens.** The CLI one-liner uses a dedicated join-token
resource rather than a WebUI invitation bundle:

- Table/repository `node_join_tokens`: `token_id`, unique `token_hash`, label,
  nullable `intended_node_id` (null = shared across fresh nodes; set = bound to
  one node), `max_uses` (bounded, admin-chosen; one-time=1), `use_count`,
  `expires_at`, `created_at/by`, `last_used_at`, `revoked_at/by`,
  `revoke_reason`, audit fields. Optional link to an invitation when a
  node-bound CLI token is created.
- Created/listed/revoked only by admin CLI `chvctl node join-token
  create|list|revoke` (capability gated on multi-host + node CA issuer +
  credential encryption). Creation returns the plaintext token exactly once
  plus expiry/max uses/CP URL/CA fingerprint/one-liner; list never returns it.
  Token use is audit-logged (token id, node id, outcome); token material is
  never stored/logged.
- Effective token validation requires `revoked_at IS NULL`, unexpired,
  `use_count < max_uses`, and `intended_node_id IS NULL OR = node_id`; every
  accepted use increments `use_count` atomically in the short enrollment
  transaction. Refusals/wrong node/expired/revoked/active/tombstone/failed
  commit consume no use and issue no cert. Concurrent uses cannot exceed
  `max_uses`; one committed enrollment per node id with exactly one winner race.
- A shared token authorizes **enrollment only** (token-only CSR endpoint); it is
  never accepted for mTLS/steady-state RPCs and is not derived from or usable
  as `jwt.secret`. Revoking/expiring it stops future joins but does not revoke
  already-issued managed node certificates.

### 5.2 API / BFF contract

Add explicit new endpoints; do **not** overload the existing
`/v1/nodes/enroll` recovery route (keep it, document it as legacy recovery or
add a clearer deprecation alias). Proposed routes (names are placeholders to be
fixed in the contract PR):

| Route | Role | Request | Response |
|---|---|---|---|
| `POST /v1/nodes/enrollment-invitations` | admin | `{node_id, display_name?, expected_advertise_addr, expires_in_seconds?}` (address required in first UI slice unless an explicit node-side flag contract is chosen) | Non-secret `invitation` projection **plus** one-time `join_bundle` (fields per §5.3). `Cache-Control: no-store`, `Pragma: no-cache` on success and error. |
| `GET /v1/nodes/enrollment-invitations` | viewer/operator/admin read | pagination/filter | Invitations without secrets: id, node_id, state, expires_at, created_by, consumed_at, cancelled_at, capability/error context |
| `POST /v1/nodes/enrollment-invitations/cancel` | admin | `{invitation_id, reason?}` | Cancelled projection + audit id; idempotent |
| `GET /v1/nodes/enrollment-invitations/{invitation_id}` | same as list | none | Non-secret status for polling |
| `GET /v1/nodes/enrollment-capabilities` (or include in settings) | viewer | none | `{available, reason_code?}` derived from runtime state: topology == multi-host AND CA issuer present AND credential encryption available (single-host with TLS/CA must still be unavailable) |

Error codes (typed, stable, non-secret):

- `NODE_ENROLLMENT_UNAVAILABLE` (topology not multi-host or no node CA/key)
- `NODE_ENROLLMENT_ID_INVALID` (format/safety component)
- `NODE_ENROLLMENT_NODE_EXISTS` / `NODE_ENROLLMENT_TOMBSTONED`
- `NODE_ENROLLMENT_PENDING_EXISTS` (with existing invitation id)
- `NODE_ENROLLMENT_INVITATION_NOT_FOUND`
- `NODE_ENROLLMENT_INVITATION_EXPIRED` / `ALREADY_CONSUMED` / `CANCELLED`
- `NODE_ENROLLMENT_TOKEN_NODE_MISMATCH` (from `EnrollNode` refusal path)
- `NODE_ENROLLMENT_CREDENTIALS_UNAVAILABLE` (credential encryption key missing,
  existing fail-closed enrollment prerequisite)

Router/auth wiring is part of the deliverable, not implicit. `router.rs` layers
CSRF/auth per sub-router; `admin_router_with_guest_agents_and_tls` does not
authenticate an arbitrary new router. Build separate read and admin
sub-routers (or explicitly layer each): read routes get
`csrf_protection` + chosen role-floor middleware; create/cancel get
`csrf_protection` + `admin_middleware` and handler-level admin checks; every
response including 4xx/5xx gets `Cache-Control: no-store` and `Pragma:
no-cache`. Test anonymous, viewer, operator, admin, `must_change_password`,
CSRF 415 on form POST, and disabled topology.

Audit classification: unknown non-GET `/v1/*` paths are treated as mutations
unless added to `is_read_shaped_post`; either use GET for list/get/poll or add
them explicitly as read-shaped so they do not create false mutation rows. Add
action mappings in `crates/chv-webui-bff/src/audit.rs` (for example
`node.enrollment_invitation_create`, `...cancel`) and ensure middleware adopts
the ticket inside the creation/cancellation store transaction. Audit only
invitation id/node id/expiry/actor; never token/private key/certificate PEM.
Add typed event/audit rows for consumed/cancelled; existing `EnrollNode` audit
remains authoritative for enrollment commit. Denied/failed requests must be
audited without body/secret leakage.

`proto/webui/webui-bff.proto` currently declares `WebUiQueryService` /
`WebUiMutationService` as descriptor/type contracts with no Rust Tonic server
implementation; the runtime BFF is Axum JSON. Decide explicitly: if these new
routes are HTTP-JSON-only, document them in
`docs/specs/spec/webui-api-bff-spec.md` and do not add unserved RPCs to the
proto; if proto types are used, add the generated/consumed contract and tests.
Never modify existing messages incompatibly (`proto/buf.yaml` FILE breaking
rule). Update `docs/specs/contracts/chv-cluster-api-v1.md` §3.4 for invitation
operations, refusal codes, and the replay decision. Update
`docs/specs/spec/webui-api-bff-spec.md` with one-time secret/no-store rules and
response fields. Keep legacy `/v1/nodes/enroll` semantics/response unchanged.

Abuse/caps (must be concrete in schema/API, not only threat-list prose): TTL
min/default/max (proposal 5 min / 15–30 min / 1 h ceiling), max pending
invitations per node/global, per-actor create rate, request-size/token/PEM field
bounds, non-enumerating enrollment refusals for unauthenticated callers, and
bounded cleanup retention preserving audit evidence.

### 5.3 Join bundle format and contents

A single versioned artifact `chv-join-<node_id>.chvjoin`: **strict versioned
JSON (UTF-8) consumed by a compiled shipped helper** (`cmd/chv-node-join`,
invoked by `install.sh --role=node --join-bundle ...`). Do not parse secrets
with shell/awk/sed and never `source`/`eval` bundle content. The helper and its
packaging are committed deliverables: release tarball, `.deb`/`.rpm` manifests,
node-role binary install, Makefile assembly, and package smoke tests. (A
shell-only strict allowlist parser is acceptable only with maintainer sign-off
and an equivalent malformed-input test suite.)

Identity/trust fields:

```json
{
  "schema_version": 1,
  "control_plane_url": "https://cp.example:8443",
  "node_id": "hv-01",
  "expected_advertise_addr": "192.0.2.11",
  "expires_at": "2026-12-29T12:30:00Z",
  "ca_fingerprint_sha256": "…",
  "node_ca_fingerprint_sha256": "…",
  "cp_server_ca_pem": "-----BEGIN CERTIFICATE-----…",
  "cp_client_ca_pem": "-----BEGIN CERTIFICATE-----…",
  "node_ca_pem": "-----BEGIN CERTIFICATE-----…",
  "bootstrap_certificate_pem": "-----BEGIN CERTIFICATE-----…",
  "bootstrap_certificate_serial": "…",
  "bootstrap_private_key_pem": "-----BEGIN PRIVATE KEY-----…",
  "bootstrap_token": "…"
}
```

Rules:

- **Do not include** `jwt.secret`, user JWT signing keys, credential
  encryption keys, CA private keys, or migration CA keys.
- File is one-time sensitive material: response `no-store` on success/error;
  UI downloads directly as a blob and warns that browser downloads persist to
  disk; place it mode `0600` on the node and delete it after enrollment. Revoke
  any `URL.createObjectURL` handle after download.
- **Trust anchors are not self-certifying.** The in-bundle fingerprint only
  proves internal consistency. Display the CP server CA SHA-256 (DER)
  fingerprint for out-of-band comparison with the control-plane UI/`chvctl`
  before trusting. Pin `cp_server_ca_pem` as the CP server trust anchor and
  distinguish the three public CAs: `cp_server_ca` (node trusts CP server),
  `cp_client_ca` (agent verifies CP client), `node_ca` (verifies bootstrap
  client cert / managed node cert). Require distinct trust domains.
- **Strict bundle validation before any service/config/network change:** exact
  `schema_version`; `deny_unknown_fields`; bounded file size (for example
  <= 256 KiB) and bounded token/PEM fields; HTTPS URL with no embedded
  credentials/query/fragment; expiry and NotBefore with bounded skew;
  cert/key public-key match; PEM type checks (no private key in CA fields);
  bootstrap cert clientAuth-only, CN/first DNS SAN == `node_id`, marker/class
  valid, chains to `node_ca_pem`, serial matches invitation; no unexpected
  secret fields; reject duplicate keys/malformed JSON. Never include secrets
  or PEM bodies in error text/logs.
- **Node's CP server verification** before starting services: connect/validate
  CP server leaf chains to the pinned `cp_server_ca_pem`, covers the URL host
  via SAN/DNS, has `serverAuth` EKU and valid time bounds; no insecure
  hostname bypass. Failure aborts before staging into `/etc/chv`.
- Staging root-only `0700` on tmpfs, files `0600`, cleanup trap removes
  staging secrets; installed modes match existing role install (`0640
  root:chv` for keys/token, `0644` public certs).
- **Advertise address is deterministic.** First UI slice requires a valid
  unicast `expected_advertise_addr` at invitation creation (or bundle may omit
  it only when the operator supplies explicit `--advertise-addr` at join); use
  the same parsed IPv4/IPv6 unicast validation in service, helper, and
  installer. Do not auto-detect silently. If both bundle and flag are present,
  require exact equality. On enrollment, an expected-address mismatch is
  refused before token consumption/cert issuance and leaves the invitation
  pending.
- The bundle does not include CHV binaries/release artifacts; install release
  packages/tarball first through the existing verified path. Copyable command
  contains only paths/flags, never the token/private key.

### 5.4 Node-side join flow

Short term:

```bash
sudo ./install.sh --role=node --join-bundle /root/chv-hv-01.chvjoin
```

The join mode is **new-host-only** and must be an explicit alternate input
contract to `install.sh`:

- `--join-bundle` is mutually exclusive with legacy node credential flags
  (`--node-id`, `--control-plane-url`, token/cert/key/CA flags, secret flags)
  except clearly defined safe overrides (`--advertise-addr`, `--agent-bind` if
  needed); reject ambiguous combinations at parse time.
- Keep parse-only validation (`CHV_INSTALL_ROLE_VALIDATE_ONLY=1`,
  `--role=node` negative tests) independent of bundle contents: it must not
  open the bundle path. Validate/stage the bundle in a separate preflight at
  the top of `main()`, before `wipe_deployment`, `prepare_role_reinstall`, any
  service stop, config write, or network change.
- **Fresh-host preflight:** refuse before touching anything if
  `chv-controlplane`, `chv-agent`, `chv-stord`, or `chv-nwd` is active, an
  existing CHV identity/database is present, or workloads exist. Do not call
  the current `prepare_role_reinstall` path (it stops services and deletes
  network state); only an explicit separate decommission/wipe flow may replace
  an existing host.
- This command never contacts or modifies the remote control plane or any
  existing cluster node. The control plane binary/schema upgrade is a separate
  planned operation (§7 Phase 0.5).

It should:

1. Parse/validate the bundle, expiry, trust anchors, and advertise address as
   specified in §5.3 before touching services or persistent state.
2. Run the fresh-host preflight above; fail closed with no service stop,
   `daemon-reload`, config write, or network deletion on refusal.
3. Stage files in root-only `/run/...`; verify cert identity/chain/marker and
   token format; then install the same node files as today (`agent.toml`,
   bootstrap cert/key/token, CP server/client CA, node CA public cert).
   **Never write/copy/derive `jwt.secret` from a join bundle.** Update
   `AgentConfig`/agent startup so a join-mode multi-host node starts with no
   `/etc/chv/jwt_secret` and no accidental auto-materialization: either console
   is explicitly disabled/not started and reports unavailable, or per-node
   console trust is implemented first. An explicit legacy `--jwt-secret-file`
   opt-in may retain old behavior with a warning, but is never sourced from the
   bundle and is not required for join. Extend existing role-install config
   tests instead of weakening validation.
4. Start `chv-stord`, `chv-nwd`, `chv-agent` **on this new host only**, after
   validation; install systemd units here if needed. Never call nginx reload or
   any command against the control plane.
5. On successful enrollment, the agent writes its managed identity generation
   as today; installer prints how to verify in the UI/`chvctl node list` and
   advises/removes the bootstrap files and bundle after the node reaches a
   ready/fresh state. Document that enrollment itself is online and does not
   restart any existing service.

### 5.4.1 CLI one-liner join with shared token (required)

The first server exposes a simple CLI onboarding path in addition to the WebUI
invitation flow:

1. **First server / control plane:** an admin runs
   `chvctl node join-token create --label <name> [--ttl 30m] [--max-uses <n>]
   [--intended-node-id <optional>]`. Output shows the token once, token id,
   expiry/max uses, CP URL, CP server CA SHA-256 (DER) fingerprint, and a
   copyable one-liner. The token is a dedicated shared join token (not
   `jwt.secret`); creation/list/revoke is admin-only and audited; the CP is not
   restarted and no migration runs.
2. **One-liner on a fresh compute node:** downloads and verifies the CHV
   installer/release artifact over verified HTTPS (signature/checksum from a
   trusted release manifest or first-server-signed artifact; no unauthenticated
   `curl | bash`), then runs `install.sh --role=node --join-token-env
   CHV_JOIN_TOKEN ...` (or `--join-token-file`/`--join-token-stdin`; never
   token in URL/logs/audit, and preferably not in argv/shell history). Example
   shape (exact URL/verification command finalized in contract PR):

   ```bash
   curl -fsSL https://<first-server>:8443/install-node.sh -o /tmp/chv-install-node.sh \
     && curl -fsSL https://<first-server>:8443/install-node.sh.sha256 | sha256sum -c - \
     && sudo --preserve-env=CHV_JOIN_TOKEN bash /tmp/chv-install-node.sh \
          --role=node --join-token-env CHV_JOIN_TOKEN \
          --control-plane-url https://<first-server>:8443 \
          --ca-fingerprint <sha256> --node-id <node_id> \
          --advertise-addr <unicast-ip>
   ```

   The installer uses the same fresh-host preflight as bundle join (refuse
   existing CHV services/identity/workloads before any stop/wipe/config/network
   change), stages files root-only, installs the release packages/tarball as the
   compute-node role, does not write or auto-materialize `/etc/chv/jwt_secret`,
   and starts `chv-stord`/`chv-nwd`/`chv-agent` on the new host only. It never
   touches the CP or existing nodes.
3. **Token-only CSR enrollment:** the node/helper generates its keypair
   locally and builds a CSR with `CN`/DNS SAN = `node_id`. It verifies the CP
   server leaf chains to the pinned `cp_server_ca`/fingerprint, covers the URL
   host, has `serverAuth` EKU and valid time (no insecure hostname bypass), then
   calls a first-contact token-authenticated enrollment endpoint (new gRPC RPC
   `JoinNode` or explicitly defined HTTPS/Axum JSON endpoint; no client cert
   required before issuance) with node id, advert address, agent version, CSR,
   and join token. The node validates the response cert/chain/marker/serial and
   writes only its own private key plus public CA/chain material; no private key
   ever leaves the node.
4. **CP processing:** token-aware preflight checks hash, revocation, expiry,
   max uses/intended node, node id valid/not tombstoned/not active for
   `intent_kind = new`, advertise address, CA availability/credential
   encryption, and CSR identity/EKU/key match. Refusals are typed/non-enumerating
   for unauthenticated callers, audited without secrets/CSR bodies, and consume
   no token use. CP signs managed node certificate(s) with managed marker and
   collision-free canonical serial outside the SQLite write transaction. A short
   SQL-only `BEGIN IMMEDIATE` transaction re-checks token/use/expiry/revocation/
   active/tombstone, atomically consumes one use (or marks one-time used),
   records issued-serial history, commits node/enrollment/inventory/per-node
   credential/audit outbox (reusing/extending `commit_enrollment`), and emits
   invitation/active-node audit state. If signing succeeds but commit fails, no
   certificate is returned, token use is not consumed, and reserved serial/key
   material is discarded/retired with no usable orphan credential.
5. **After enrollment:** response returns managed node identities, node CA and
   CP trust-chain public certs, per-node agent credential/enrollment metadata,
   and no CP private keys or `jwt.secret`. Node starts agent as a managed node
   over mTLS; Hosts shows the real node. Console remains explicitly
   disabled/unavailable until per-node console trust (§5.6/Phase 4). Shared
   token revoke/expiry/max-use limits affect only future joins; already-enrolled
   nodes keep normal lifecycle/rotation/revocation behavior.

This path is required in the implementation scope, not only as a future
Option-C aspiration. Existing Option B bundle join and legacy manual flows
remain but share token validation, certificate-class/serial rules, audit,
capability gates, fresh-host preflight, and zero-interruption acceptance.

### 5.5 Backend boundaries and wiring

Current BFF cannot depend on `chv-controlplane-service` (the service crate
already depends on the BFF). Use the established pattern from
`crates/chv-controlplane-service/src/api/agent_admin.rs`: put the
enrollment service and browser-facing admin router in
`chv-controlplane-service`, requiring `chv_webui_bff::auth::BearerToken`,
`AuditTicket`, and BFF error conventions, then mount the router in
`cmd/chv-controlplane/src/bootstrap.rs` alongside the BFF and guest-agent admin
routers.

Suggested components:

- `crates/chv-controlplane-store/src/node_enrollment.rs` (new repository):
  atomic create/list/get/cancel for invitations and shared join-token
  create/list/revoke/use, token validation with intended node/revocation/expiry/
  max-uses for every token kind, invitation state CAS/expiry strategy, unified
  serial allocation, and transaction-participating helpers to consume invitation/
  join-token use + retire bootstrap serial in the `commit_enrollment`
  transaction. Do not call public self-transacting `revoke*` methods from inside
  enrollment.
- `crates/chv-controlplane-service/src/node_enrollment.rs`: invitation and
  join-token service; uses shared `Arc<dyn CertificateIssuer>` (extend with a
  bootstrap-certificate issuance method and CSR-managed issuance or separate
  issuer trait), token generation, expiry/TTL/max-use policy, capability
  detection from actual runtime state (multi-host + issuer + credential
  encryption), audit ticket coupling. Mint key/cert or sign CSR before the short
  SQL transaction. Add token-only CSR first-contact endpoint/RPC (`JoinNode`)
  with its own explicit auth/rate-limit policy (token bearer over verified CP
  TLS; no client cert required).
- `crates/chv-controlplane-service/src/api/node_enrollment.rs`: read and admin
  routers with explicit CSRF/auth layers and view-model projections, typed
  errors, no-store headers on all outcomes, disabled router returning
  `NODE_ENROLLMENT_UNAVAILABLE` for single-host/missing CA even when TLS/CA is
  configured on single-host.
- `cmd/chv-controlplane/src/bootstrap.rs`: construct the service with the same
  node CA issuer used by enrollment; pass topology/config flags; mount routes
  alongside BFF/guest-agent routers, not as an unlayered merge.
- Verification/migration plumbing: `cmd/chv-controlplane/migrations/0117_*.sql`
  pinned in `tests/fixtures/immutable-migrations.sha256`; migration runs only
  in the planned CP upgrade startup path, not add-host request paths.
- `crates/chv-config/src/lib.rs`, `cmd/chv-agent/src/main.rs`, role-install
  config tests: join-mode config without `jwt_secret`/auto-materialization and
  explicit console-disabled behavior; legacy single-host/legacy-node config
  unchanged.
- `proto/webui/webui-bff.proto` only if actually served/types consumed (do not
  add unserved RPCs); `ui/src/lib/bff/types.ts` and a new
  `ui/src/lib/bff/node-enrollment.ts` (or extend `nodes.ts`).
- `crates/chv-webui-bff/src/audit.rs`: route→action/read-shaped mapping and
  redaction assertions.
- CLI: `cmd/chvctl` `node join-token create|list|revoke` commands (one-time
  token/one-liner output, non-secret list, capability/audit integration);
  optional `chvctl` invitation parity.
- Installer/helper: `scripts/install.sh`, `cmd/chv-node-join` (bundle and
  token-only CSR modes), first-server download/one-liner endpoint or signed
  release manifest serving, Makefile / release tarball / `.deb`/`.rpm`
  manifests, binary install in node role, and offline/malformed-input/package
  smoke contract tests.
- Proto: additive token-only CSR RPC/messages in
  `proto/controlplane/control-plane-node.proto` if gRPC is selected by the ADR
  (regenerate `gen/rust`); otherwise document the HTTPS endpoint contract and
  tests.

### 5.6 Certificate-class and bootstrap hardening (required before UI exposure)

The current node CA signs both managed node certificates and OpenSSL-minted
bootstrap certificates with `CN/DNS=node_id`; peer identity does not inspect a
certificate class. A bootstrap key is therefore a full node identity until
expiry (legacy script default 30 days), and the enrollment interceptor skips
the revocation denylist. Closing this is blocking.

1. **Concrete certificate classes.** Define a typed class derived from the
   presented X.509 leaf in `peer_identity.rs` (not from wire fields/token):
   managed node certs carry a managed marker; new bootstrap certs carry an
   unambiguous non-managed bootstrap marker (dedicated extension or OU, parsed
   and tested). New bootstrap certs: clientAuth-only, generated keypair
   returned once, `CN`/first DNS SAN = `node_id`, lifetime = invitation TTL +
   small skew (default <= 1 h ceiling). New managed certs must be marked so
   steady-state acceptance can require managed class.
2. **Enforce class on every RPC path.** Steady-state services accept managed
   class only. `EnrollNode` accepts bootstrap class (and legacy policy below)
   only with a valid, pending, unexpired invitation/token bound to the asserted
   node. `RotateNodeCertificate` and `ReportBootstrapResult` (non-`EnrollNode`
   RPCs in the same enrollment service) accept managed class only and reject
   bootstrap-class certs synchronously, not via the async 5 s revocation
   snapshot. `EnrollNode` must also synchronously verify the presented
   bootstrap serial belongs to a pending/unexpired/unconsumed invitation for
   this node; a retired/cancelled/expired bootstrap cert is rejected even if a
   later valid token exists for the same node id.
3. **Immediate durable retirement/cancellation.** Store the bootstrap serial
   on the invitation. Adds transaction-participating store helpers so
   `commit_enrollment` inserts the retirement row and marks invitation
   consumed in the same `BEGIN IMMEDIATE` transaction as token consumption/node
   upsert/audit (current `commit_enrollment` has no revocation write and public
   `revoke*` helpers self-transaction). Cancellation/expiry must also make the
   token unusable and the bootstrap serial non-usable synchronously, including
   before any node row exists; choose a store representation that does not
   require an existing nodes row or explain the equivalent durable check.
   Revocation matching must use canonical serials and must not rely on
   truncating OpenSSL serials to 8 hex. New serials use unified global
   allocation (§5.1) so retiring one can never deny a live managed cert.
4. **Legacy compatibility is explicit.** Do not imply the marker protects
   legacy unmarked openssl certs: they are indistinguishable from unmarked
   managed certs at X.509 level. Choose and document a bounded compatibility
   policy (for example managed-marker rollout before strict enforcement, with
   an operator-visible list of unmarked serials and a cutoff/config gate), and
   a sunset/disable switch for legacy `/internal/bootstrap-token` seeding and
   unbound legacy enrollment. Keep nullable legacy token rows working only as
   explicitly documented; never use the loopback seed route in WebUI enrollment
   and keep it blocked at nginx/edge (test proxied requests cannot reach it).
5. **Preflight before issuance.** Add a read-only token-with-node preflight
   checking hash, one-time/reusable, unexpired, not revoked, intended node,
   invitation pending, active/tombstone policy, credential encryption, and CA
   availability before minting any certificate. Re-check atomically in the
   transaction; wrong-node/cancelled/expired/active-node refusals issue no
   cert, consume no token, and leave invitation state usable per policy.
   Simultaneous enroll/cancel/enroll has exactly one winner.
6. **Serial normalization and immediate check tests.** Cover CHV 8-hex and
   legacy OpenSSL binary/long-hex serials (bounded canonical DER integer hex,
   no truncation/padding), durable rejection on `EnrollNode`,
   `RotateNodeCertificate`, `ReportBootstrapResult` before snapshot refresh,
   class rejection on every steady-state RPC, and no collateral denial of
   existing managed node certs. Test legacy compatibility per chosen policy.
7. **Update legacy tooling/docs.** Update or deprecate
   `scripts/mint-node-bootstrap.sh` / `gen-node-bootstrap-cert.sh` and the
   runbook (shorter TTL, marker, invitation/online path) with a sunset date.

### 5.7 UI design

- `/nodes` header action (admin only): **Add host** using
  `InventoryListPage`'s `headerActions` snippet; empty-state hint becomes
  action-oriented ("Add your first host" with button for admins; truthful
  read-only message for non-admins).
- `AddHostModal` (or wizard) under `ui/src/lib/components/nodes/`:
  1. **Identity**: `node_id` input with live validation (same regex/length and
     unsafe-path-component rules as installer/service); warn "node ID is the
     TLS identity and cannot be changed"; expected management IP (required for
     the first UI slice unless explicit join-flag path selected, same parsed
     unicast validation); optional display name. Do not auto-issue just by
     opening the modal — issue only on explicit confirmation.
  2. **Issue invitation**: explanation of what will be created, expiry (e.g.
     30 min), admin/permission state; call create mutation; handle typed
     errors inline. Use `mutateWithRefresh()` with node/invitation cache
     patterns.
  3. **One-time bundle**: show expiry countdown, CP server CA fingerprint for
     out-of-band comparison, a **Download join bundle** button (Blob from
     response; never persisted), copyable `install.sh` command; prominent
     "shown once" warning; discard bundle from state on close, route change,
     component destroy, session reset, and logout; revoke object URLs. Do not
     render secrets into URL, localStorage, sessionStorage, console, or toasts.
     Warn browser download persists to disk and must be mode 0600/deleted after.
  4. **Waiting / verify**: invitation status polling while modal/list is open
     (or page refresh tick); abort/stop polling on close/unmount/route change,
     ignore stale responses, back off on errors, stop on terminal states; on
     consumed invalidate `nodes:` and navigate/link to `/nodes/<node_id>`; on
     expired/cancelled show reissue action; admin can Cancel invitation with
     confirm dialog and reason. Pending lists never re-display secrets.
- Pending invitations presentation: a compact "Pending invitations" section
  above/beside Hosts table (or filterable banner), showing node_id, created_by,
  expires-in, status, actions (Cancel, copy command only if bundle still held
  in session; never re-show secret). Do not insert pending rows into host
  counts, capacity, placement, or node detail routes.
- BFF modules/types/tests mirroring `monitoringAgents.ts` and
  `GuestAgentEnrollDialog.svelte` conventions; components kept under ~300 lines;
  extract validation/countdown helpers; use existing Modal/Button/FormField and
  design tokens; accessibility focus/aria-live.
- Role gating: read role from existing auth store/cookie hints; server still
  enforces `require_admin`; tests for viewer/operator/admin rendering and
  backend 403.
- Capability gating: if `enrollment-capabilities` says unavailable (single
  host/no CA), hide/disable Add host with explicit reason; never show a form
  that will fail late.

### 5.8 Failure handling, concurrency, idempotency

- Creation: validate node id/address first; reject removed/tombstoned node ids
  and active node ids for `intent_kind = new` in the transaction, not only at
  invite time; if a pending unexpired invitation exists, return conflict with
  its id (UI offers Cancel and reissue, never silently mint parallel secrets).
  Expiry must not leave a stale row blocking reissue. Optional `replace` flag
  may cancel + recreate only with explicit confirmation and one transaction.
  Mint before the short SQL transaction; discard minted material if insert or
  response fails.
- Cancellation/expiry: idempotent; second cancel returns already-cancelled;
  token hash unusable; bootstrap serial synchronously unusable/retired even if
  no node row exists; audit once (aligned with revocation idempotency policy);
  all state changes and audit ticket adoption in one transaction. A future
  reissued invitation must not revive a cancelled bootstrap certificate.
- Consumption race: token consumption, invitation `pending -> consumed` CAS,
  bootstrap serial retirement, node upsert, and audit outbox are in the same
  SQLite transaction; concurrent `EnrollNode` attempts serialize; exactly one
  wins; loser gets typed refusal and no partial node/invitation state. A
  wrong-node/expired/cancelled/active-node refusal happens before issuance and
  leaves token unincremented/unconsumed as specified.
- Active-node protection: adding a host must never overwrite an existing active
  node's cert serial, endpoint, or per-node credential. Re-enrollment of a
  revoked/offline node is a separate explicit workflow; tombstones always
  refused.
- Late agent after expiry/cancel: token refusal leaves node absent; bootstrap
  cert rejected synchronously on steady-state and enrollment even with a later
  valid token for the same node; operator creates a fresh invitation. Expired
  invitations retained for bounded history then pruned; cleanup must not touch
  consumed/audited evidence.
- Enrollment failure after token consumption (e.g., credential encryption
  unavailable) must remain fail-closed before token consumption/cert minting
  (existing preflight ordering); invitation stays pending usable if token not
  consumed. If issuance happened before a failed commit, never return cert,
  retire/account for reserved serial, and do not leave usable orphan material.
- Polling/list cache: invitation list/get must never return secrets and should
  be uncached or very short TTL; after consume/cancel invalidate `nodes:` and
  invitation cache; add targeted refresh hooks. Prefer GET for status polling.
- Typed observability: counters for invitations issued/consumed/expired/
  cancelled/refused by reason; tracing spans with invitation id/node id only;
  no secrets/certificate bodies/tokens/PEM in logs, error strings, metrics,
  audit, DB, or events.
- Zero-interruption: implement and test §3.5 invariants (no existing service
  stop/restart/reload/config rewrite, no long write lock, no collateral cert
  denial, no quorum regression, fresh-node-only join). Add a test/lab assertion
  that existing PIDs/NRestarts are unchanged and in-flight VM operations and
  consoles continue during invite/enroll.
- Shared CLI join tokens: create/list/revoke are admin-only audited mutations
  with no CP restart; list output never includes token; concurrent uses enforce
  `max_uses` atomically; wrong-node/expired/revoked/active/tombstone/refused
  CSR consume no use and return no cert; failed commit leaves no usable orphan
  serial/cert; already-enrolled nodes are unaffected by token revocation/expiry;
  token material never appears in logs/audit/argv/URL/DB.
- One-liner/CLI join: fresh-host preflight and artifact/CP-TLS verification run
  before any install/service/config/network change; missing/invalid token fails
  closed with clear non-secret diagnostics; no `jwt.secret` is written or
  auto-materialized; console reports disabled/unavailable; one-liner touches
  only the new host.
- `bootstrap_tokens` legacy rows/CLI scripts remain compatible only under the
  explicit legacy policy §5.6; `POST /v1/nodes/enroll` recovery route kept (or
  deprecated alias) with corrected docs; UI wrapper stops implying it enrolls.
  Legacy `/internal/bootstrap-token` stays edge-blocked and must not be used
  by WebUI.

---

## 6. Security / threat model checklist

- **Secret exposure**: one-time response/bundle only; no-store; redacted audit/
  events/logs; no query params; browser memory discarded on close; file mode
  guidance and delete-after-enroll.
- **Credential replay**: single-use hash atomic consumption; expiry; intended
  node binding; bootstrap marker denied on steady-state; serial retired on
  enrollment; cancellation invalidates token and bootstrap path.
- **Impersonation / certificate class**: mTLS peer identity remains bound to
  `CN=node_id`; typed class parsed from leaf certificate; managed-only on
  steady-state/rotation/bootstrap-result; bootstrap-only on `EnrollNode` with
  pending invitation; node id format/path-component validation; reject
  tombstoned/duplicate/active-node clobbering; bootstrap cert cannot outlive
  invitation or act as managed identity. Legacy unmarked cert policy explicit.
- **Serial safety**: canonical serial handling for new 8-hex and legacy
  OpenSSL serials; unified collision-free allocation; durable same-transaction
  retirement/cancellation; immediate checks not waiting 5 s snapshot; no
  collateral denial of live managed certs; tests for binary/long serials.
- **CA key protection**: CA key stays in control-plane process/config, readable
  only by service identity; capability fails closed if cert/key absent/mismatch;
  BFF never reads it; no cert/key private material at rest in invitation
  tables; migration CA private key never enters node bundle; passive peer does
  not serve enrollment admin routes.
- **Shared secrets / console**: `jwt.secret`/user JWT/console JWT/agent legacy
  token excluded from bundle and from node config; no auto-materialized
  `/etc/chv/jwt_secret`; join node starts without it and console explicitly
  disabled/unavailable until ADR-029 §6.1 per-node console trust, or explicit
  out-of-band legacy opt-in with warning. Changes to `AgentConfig` validation
  and agent console startup are part of the plan.
- **Shared CLI join token**: dedicated enrollment-only high-entropy bearer
  token (not `jwt.secret`), admin-only create/list/revoke, hashed at rest,
  one-time display, bounded TTL/max uses, optional node binding, rate-limited,
  audit/redaction, revocable without affecting enrolled nodes, never usable for
  mTLS/steady-state RPCs. First-server CLI must not print it into logs; one-liner
  prefers env/stdin/file over argv/history and never puts it in URLs.
- **One-liner supply chain**: download/install command verifies CP TLS
  (system trust or pinned CA fingerprint) and release artifact signature/
  checksum from a trusted source before execution; no unauthenticated
  `curl | bash`; fresh-host preflight before download/install actions that
  change host state; token-only CSR means no CP-generated node private key.
- **Authorization / CSRF / audit**: admin-only create/cancel; viewer read
  policy fixed in contract; explicit per-subrouter `csrf_protection` +
  `admin_middleware`/read middleware; role tests incl. `must_change_password`;
  GET or read-shaped classification for polling; no-store headers on all
  responses incl. errors; `AuditTicket` adoption in same tx; body-free
  allowlisted metadata; secret redaction tests over logs/audit/DB/errors.
- **Transport / bundle trust**: pin CP server CA SHA-256 (DER) out-of-band;
  node verifies CP server leaf chain/SAN/hostname/serverAuth/time; separate
  CP-server/CP-client/node CA trust domains; include public node CA cert to
  verify bootstrap cert; strict schema/size/URL/PEM checks; no insecure mode
  in production (multi-host already refuses `CHV_ALLOW_INSECURE`).
- **Denial/abuse / locks**: concrete TTL/default/max, per-node/global pending
  caps, per-actor rate limit, request/field bounds, short SQL-only transaction
  without key signing under write lock; rate-limit enrollment attempts; avoid
  token/node enumeration to unauthenticated callers (generic agent refusal;
  admin UI may show typed state); bounded cleanup preserving audit evidence.
- **Topology/passive CP / quorum**: only active serving CP exposes BFF/admin
  routes; capability uses runtime topology + issuer + credential encryption
  (single-host with TLS/CA still unavailable); passive replication peer never
  serves; adding a node must not increase voting/quorum denominator before
  healthy admission (ADR-030 staging).
- **High-risk PR evidence**: update `CONTRIBUTING.md` requirements, add tests
  under store/service/BFF/installer/UI/config, plus nested-KVM 2-node lab
  evidence for create invite → download bundle → fresh-node install/join →
  node TenantReady, cancel/expiry/wrong-node/refusal cases, and zero-
  interruption checks in §3.5 (PIDs/NRestarts unchanged, continuous probes,
  in-flight VM/console unaffected, no existing config/nginx change).

---

## 7. Phased implementation plan

Each phase is independently reviewable and should carry explicit high-risk
disclosure where applicable. Cheapest validation first, then full required
checks before completion.

### Phase 0 — Decisions, contract, and threat model (docs + proto)

Deliverables:

- New ADR (next free number, e.g. ADR-058) or amendment to ADR-029/030:
  enrollment invitation lifecycle, shared CLI join-token lifecycle/max-uses/
  revocation, token-only CSR `JoinNode` trust/endpoint design, one-liner
  download/verification contract, certificate-class markers/legacy policy,
  join-bundle trust model, bootstrap-cert retirement/canonical serials, no
  shared `jwt.secret` / console-unavailable config, zero-interruption
  invariants, membership/quorum staging for joining nodes, fresh-node-only join,
  Option B → Option C evolution.
- Update `docs/specs/contracts/chv-cluster-api-v1.md` §3.4 with invitation
  operations, refusal codes, and the replay semantics decision (align doc with
  fail-closed current code unless a secret-free idempotent response is chosen);
  update `docs/specs/component/webui.md` and
  `docs/specs/spec/webui-api-bff-spec.md` for one-time secret/no-store rules,
  pending-invitation UI, and HTTP-JSON vs proto contract decision.
- Do not add unserved RPCs to `proto/webui/webui-bff.proto`; only add
  additive/consumed types if the HTTP-JSON-only decision says to. Respect
  `buf.yaml` FILE breaking rule.
- Lock the previously open decisions with recommendations: TTL min/default/max
  (5 min / 15–30 min / 1 h); strict JSON bundle + compiled `chv-node-join`
  helper; viewer/operator read-only listing, admin create/cancel;
  console-disabled join config (no shared secret); expected advertise address
  required in first UI slice (or explicit flag contract); re-enrollment as a
  separate explicit workflow; legacy token/cert sunset and disable switch;
  whether invite creation requires a reason/confirmation; shared CLI join-token
  CLI shape and one-liner verification/download contract; CSR endpoint protocol
  (gRPC vs HTTPS) and credential/response fields.
- ADR must explicitly distinguish the planned control-plane release upgrade
  (binary + migration `0117` restart) from add-host (no restart/migration).

Acceptance: maintainers sign off on trust model, API shape, certificate/legacy
policy, console behavior, quorum staging, and zero-interruption invariants; no
code behavior changes; docs checks pass.

### Phase 0.5 — Planned control-plane release upgrade (separate from add-host)

Deliverables:

- Ship migration `0117` (including join-token/CSR enrollment schema), new
  routes/endpoints, certificate-class enforcement, and config changes in a
  normal release upgrade; document active/passive/replica rollout order and
  compatibility window for existing unmarked certs/tokens.
- Operator docs state the one-time CP restart required to activate the feature
  version, and that add-host after upgrade never restarts or migrates anything.

Acceptance: upgrade from a pre-0117 database preserves existing nodes/tokens
per policy; no add-host path invokes migrations or offline SQLite; add-host
tests run against an already-upgraded CP with no restart.

### Phase 1 — Store and control-plane invitation service

Deliverables:

- Migration `cmd/chv-controlplane/migrations/0117_node_enrollment_invitations.sql`
  (current head is 0116): invitation table/status/unique constraints, bootstrap
  token intended-node/revoked-at columns (nullable legacy rows), indexes/checks,
  serial allocation/retirement representation. Pin in
  `tests/fixtures/immutable-migrations.sha256`; never edit old migrations.
- `crates/chv-controlplane-store/src/node_enrollment.rs` + `bootstrap_tokens.rs`
  updates: create/list/get/cancel and shared join-token create/list/revoke/use
  with persisted expiry/CAS strategy, uniform intended-node/revoked/expiry/
  max-uses checks for one-time and reusable tokens, read-only node-aware
  preflight, transaction-participating consume/retire/audit helpers,
  active/tombstone guard before upsert in `commit_enrollment`, refusal
  variants/tests, unified serial allocation against history+revocations+pending.
- `crates/chv-controlplane-service/src/node_enrollment.rs`: invitation and
  join-token service, mint bootstrap identity or sign CSR-managed cert before
  short SQL transaction via extended issuer, TTL/capability policy from runtime
  state, typed non-leaking errors, no-secret types, audit coupling,
  cleanup/rollback of minted material on failed insert; token-only CSR
  first-contact enrollment validation/response.
- Bootstrap/client-class hardening in `enrollment.rs`, `peer_identity.rs`,
  server/container interceptor policy: concrete class marker parsed from leaf,
  clientAuth/TTL, managed-only steady-state/rotation/bootstrap-result,
  bootstrap-only `EnrollNode` with pending invitation, synchronous durable
  serial/invitation check, legacy policy/cutoff, immediate cancellation.
- Config/agent join-mode support: no `jwt_secret` auto-materialization, explicit
  console disabled/unavailable, no fallback to `/etc/chv/jwt_secret` for join.
- Unit/store/service tests: atomicity/concurrency, create/consume/cancel/expire
  races, exactly-one winner, wrong node/revoked/cancelled/expired refusal before
  issuance and without token burn, active-node clobber refusal, tombstone,
  shared join-token max-uses/revocation/concurrent-use/wrong-node/CSR-mismatch
  tests, serial collision/no collateral denial, canonical 8-hex + legacy serial
  tests, bootstrap class rejection matrix (incl. existing
  `peer_identity_enforcement.rs`), no plaintext secret persisted/logged.

Acceptance: `cargo test -p chv-controlplane-store`, `-p chv-controlplane-service`,
`-p chv-config`, clippy; no UI/API exposure yet; security review of cert/marker
and transaction logic; no existing-node cert/service disruption in tests.

### Phase 2 — BFF/admin routes and join-bundle installer path

Deliverables:

- `crates/chv-controlplane-service/src/api/node_enrollment.rs` read/admin
  routers + handlers with explicit CSRF/auth middleware, typed BFF error shape,
  disabled runtime-state router when single-host/missing CA/key/credential
  encryption, no-store headers on success/error; mount in
  `cmd/chv-controlplane/src/bootstrap.rs` alongside BFF/guest-agent routers.
- Audit action/read-shaped mappings/redaction in
  `crates/chv-webui-bff/src/audit.rs`; router tests for anonymous/viewer/
  operator/admin/must_change_password/CSRF/no-store-on-error.
- Join bundle serializer/helper schema; response contract tests asserting
  excluded secrets, no plaintext persistence, no PEM/token in audit/errors/logs.
- `cmd/chv-node-join` helper + `install.sh --join-bundle` mode:
  parse-only contract independent of bundle read; preflight/staging before
  wipe/stop/network change; fresh-host-only refusal; CP trust/SAN/EKU/chain +
  node CA bootstrap validation; required advertise handling; no `jwt.secret`/
  console-disabled config; packaging/tarball/deb/rpm manifests and smoke tests;
  malformed-input/expired/wrong-CN/CA-mismatch/secret-field/absent-address
  tests; legacy flag tests unchanged.
- Optional invitation CLI parity: `chvctl node invitation create/list/cancel`
  (shared join-token CLI and one-liner are in Phase 2.5).
- Docs: `docs/DEPLOYMENT.md`, `docs/OPERATIONS.md`, multi-host runbook update
  showing WebUI/API online flow alongside legacy script; clarify
  `POST /v1/nodes/enroll` recovery semantics, `/internal/bootstrap-token` not
  for WebUI, planned CP upgrade restart vs add-host no-restart, console
  limitation on joined nodes.

Acceptance: end-to-end integration test (real CP service + test DB + installer
helper contract test) creates invitation via API, executes fresh-node join
validation/staging, simulates `EnrollNode`, observes consumed invitation/node/
retired bootstrap serial; forbidden-secret scan of bundle/log/audit/DB/errors
passes; existing-service PIDs/NRestarts and in-flight workload/console unchanged
through invite/cancel/enroll; joining an existing CHV host refuses before any
stop/network/state change; package smoke test includes helper.

### Phase 2.5 — CLI shared join token + one-liner token-only CSR enrollment (required)

Deliverables:

- Additive token-only CSR enrollment endpoint/RPC (`JoinNode`) chosen in the
  ADR (gRPC RPC in `proto/controlplane/control-plane-node.proto` or explicitly
  documented HTTPS/Axum JSON endpoint); first-contact bearer join-token auth
  over verified CP-server TLS; no client certificate required before issuance;
  node-generated keypair/CSR; CP signs managed certs with managed marker and
  canonical serial; returns node cert/chain/CA/public trust material + per-node
  agent credential, never private keys/`jwt.secret`; rate limits/non-enumerating
  refusals; token-use consumption/serial history/node enrollment/audit in one
  short `BEGIN IMMEDIATE` transaction; signing outside lock; failed commit
  returns no cert/consumes no use/retires reserved serial.
- `cmd/chvctl` `node join-token create|list|revoke`: admin-only, capability
  gated on runtime multi-host/issuer/credential encryption, one-time token +
  copyable one-liner/CA fingerprint output, non-secret list, audit action
  mappings/redaction, no CP restart; token ids/status/expiry/max uses/use count.
- `cmd/chv-node-join` token mode + `scripts/install.sh --role=node
  --join-token-env|--join-token-file|--join-token-stdin` (and optional
  `--ca-fingerprint`/`--advertise-addr`/node id); download/verify release
  artifact/installer per §5.4.1; fresh-host preflight; no `jwt.secret`/
  auto-materialized secret and console-disabled config; starts only new-host
  services; packaging/tarball/deb/rpm manifests + smoke tests; first-server
  one-liner/doc generation and verification contract.
- Tests: shared token create/list/revoke, TTL/max-uses/concurrent-use race,
  wrong node/intended-node mismatch, expired/revoked token, active/tombstone
  node, CSR identity/key/EKU mismatch, failed commit no use/orphan cert, token
  not usable on steady-state RPCs, already-enrolled node unaffected by token
  revoke/expiry, one-liner/installer malformed/invalid/verification tests,
  no secrets in argv/logs/audit/DB, fresh-host existing-CHV refusal, zero-
  interruption PIDs/NRestarts/probes/in-flight workload/console continuity.
- Docs: CLI quickstart in `docs/DEPLOYMENT.md`/`docs/OPERATIONS.md`/runbooks:
  first-server `join-token create` + one-liner; console limitation; token
  handling/revocation/expiry; not `jwt.secret`.

Acceptance: real CP service integration test + helper/installer contract test
runs `join-token create` → token-only CSR `JoinNode` → managed node rows/certs
→ node `TenantReady`; max-uses/revocation/expiry/races/failed-commit pass;
one-liner verifies CP TLS/artifact before any change; forbidden-secret scans
pass; zero-interruption invariants observed; package smoke tests include helper.

### Phase 3 — WebUI Add host experience

Deliverables:

- `ui/src/lib/bff/node-enrollment.ts` (or extension), types/endpoints, tests.
- `ui/src/lib/components/nodes/AddHostModal.svelte` + extracted
  validation/countdown/bundle-download helpers and `PendingInvitations` section;
  `/nodes` page `headerActions` + empty state + admin/capability gating;
  pending list/cancel/reissue/polling; navigation/refresh on consumed.
- Tests: component tests (no auto-issue; one-time secret cleared on close/
  route change/destroy/logout; object URL revoked; download/copy; countdown;
  expiry/cancel/reissue; polling abort/stale-response ignore; role/capability
  gating; focus/a11y), route load tests, mutation compliance
  (`mutateWithRefresh` only), BFF/router tests for role matrix/CSRF/no-store/
  read-shaped audit classification/redaction.
- Update operator vocabulary/search if needed; CHANGELOG entry; docs copy
  states console limitation and bundle file mode/delete-after-enroll.

Acceptance: `cd ui && npm test -- --run` targeted suites, `npm run check`,
`npm run build`, mutation compliance; manual UI verification against local BFF
and mocked/real control-plane state; no secrets in browser storage/URL/console/
toasts/network logs (one-time POST response no-store acceptable); capability
unavailable path truthful for single-host and non-admin.

### Phase 4 — Per-node console trust, WebUI CSR migration, and legacy bootstrap retirement

Deliverables:

- Migrate WebUI invitation flow to the token-only CSR path delivered in Phase
  2.5 (shared enrollment service/endpoint) so no bootstrap private key is ever
  minted by the CP; keep Option B bundle compatibility window for existing
  agents/installers per ADR.
- Implement per-node console signing/audience-scoped tokens (ADR-029 §6.1) so
  joined nodes no longer need shared `jwt.secret`/`console_jwt` and console can
  be enabled safely; remove legacy join requirement/flag for core-managed
  multi-host.
- Adopt guest-agent claim patterns from `monitoring_agent.rs` for claims/CSRs;
  add `chv-node-join` single-command UX (release tarball/package + optional
  cloud-init/invitation pre-seeding).
- CLI parity and deprecation path for scripts/mint-node-bootstrap.sh and
  `/internal/bootstrap-token`; update docs/runbooks/security model.

Acceptance: new ADR accepted; threat model tests show no CP-held node private
keys; 3-node nested-KVM lab evidence for join/rotation/revocation/reboot and
console trust; no capability claim beyond evidence tier.

### Phase 5 — Qualification, rollout, and docs close-out

- End-to-end nested-KVM lab evidence for both paths under `docs/evidence/`:
  WebUI create invitation → download bundle → package/tarball install join →
  node TenantReady/healthy → cancel/expired/wrong-node/refusal → re-enroll
  policy; and first-server `join-token create` → one-liner verified
  download/install/token-only CSR enroll → node TenantReady/healthy → token
  max-uses/revoke/expiry/concurrent race/refusal, with existing-service
  PID/NRestarts and in-flight VM/console continuity checks.
- Update `CHANGELOG.md`, release notes, `docs/OPERATIONS.md` troubleshooting
  table, `docs/DEPLOYMENT.md`, runbooks, and any onboarding docs.
- Verify feature gates on single-host (unavailable with honest UI/API state),
  multi-host active CP, missing CA/credential encryption key, passive peer
  absent, and upgrade from pre-migration DB with existing bootstrap tokens.
- Full repository gates per AGENTS.md: workspace nextest, doctests, workspace
  clippy/build, UI build/check/tests, `make docs-check`, migration immutability
  checks, forbidden-closing-keyword grep, git diff check.

---

## 8. Test and evidence matrix

| Area | Required tests |
|---|---|
| Store | Invitation create/list/cancel/expire with persisted/CAS expiry and unique-pending strategy; short mint-before-transaction creation; token hash only; intended-node/revoked checks for one-time AND reusable tokens; active/tombstone guard inside transaction; atomic consume/retire/audit; concurrent create/cancel/enroll races (exactly one winner); no token burn/no orphan cert; unified serial allocation/collision/no collateral denial; legacy nullable token compatibility; cleanup retention |
| Cert/service | Bootstrap cert short TTL/clientAuth-only/CN+DNS/marker; managed marker; key never persisted; wrong node/expired/cancelled/revoked/active refusal before issuance and without consuming token; credential-encryption/CA fail-closed before issuance; immediate durable retirement/cancel even without node row; OpenSSL binary/long serial canonicalization; audit contains no secrets |
| Peer identity/auth | Typed class parsed from leaf; managed-only steady-state/rotation/bootstrap-result; bootstrap only `EnrollNode` with pending invitation; synchronous denial before 5 s snapshot; retired/cancelled serial rejected even with later valid token; legacy unmarked policy/cutoff; existing revocation/rotation tests unchanged; router middleware role/CSRF/no-store/must_change_password tests |
| BFF/API | One-time response no-store + Pragma on success/error; list/get never include secret; GET/read-shaped polling doesn't create mutation audit; typed errors; audit ticket adoption/redaction; runtime capability gating (single-host+TLS/CA unavailable); cache invalidation; replay contract docs/tests aligned |
| Installer/config | Bundle strict schema/version/size/expiry/CN/EKU/marker/node-CA chain/CA-domain separation/CP-server SAN+EKU; out-of-band fingerprint; staging modes; `--join-bundle` mutually exclusive with legacy flags; parse-only validation does not open bundle; invalid bundle fails before stop/wipe/network change; fresh-host-only refuses existing CHV host before teardown; no `jwt.secret` in bundle/config and no `/etc/chv/jwt_secret` auto-materialization; console disabled/unavailable or explicit legacy opt-out; advertise required/mismatch preflight; legacy role flags unchanged; helper tarball/deb/rpm/package smoke tests |
| CLI/shared join token + one-liner | `chvctl node join-token create/list/revoke` one-time token/one-liner output, list non-secret, capability/audit/no-restart; shared token TTL/max-uses/use_count/optional intended-node; concurrent-use race cannot exceed max; wrong node/CSR mismatch/expired/revoked/active/tombstone refusal consumes no use/issues no cert; failed commit no orphan cert; token revoke/expiry does not affect already-enrolled nodes; token not accepted on steady-state RPCs; not `jwt.secret`; one-liner download/verify artifact + CP TLS/fingerprint; `--join-token-env/file/stdin`; no token in argv/logs/audit/URL/DB; fresh-host existing-CHV refusal; console-disabled/no `/etc/chv/jwt_secret`; packaging/smoke tests; zero-interruption invariants |
| UI | Wizard validation, no auto-issue, one-time secret state lifecycle on close/route/destroy/logout, object URL revoke, download/copy, countdown, cancel/reissue, polling abort/stale ignore, empty/Hosts integration, role/capability gating, console-limitation copy, accessibility, component size/compliance |
| Security | Secret scan of logs/audit/DB/bundle/config/errors; CSRF/authz; no secrets in URL/storage/console; bootstrap cert cannot impersonate after enrollment/cancel; no collateral denial of live managed cert; CA/shared-secret leakage; legacy `/internal/bootstrap-token` edge/proxy block and sunset/disable switch; concrete caps/rate limits |
| Zero-interruption | During invite/cancel/enroll and CLI `join-token`/CSR join: existing CP/agent/stord/nwd/nginx PIDs/start times/`NRestarts` unchanged; continuous health/API/console probes succeed; in-flight VM op/console unaffected; no existing config/cert/nginx change; no CP migration/SQLite offline write; reserve/quorum denominator unchanged before healthy admission; no long SQLite write-lock stall; one-liner touches new host only |
| Lab/evidence | Real nested-KVM 2-node fresh-host join with packages/tarball/helper; refusal matrix (expired/wrong-node/cancelled/active/tombstone/legacy); upgrade from pre-0117 DB/old token rows under planned CP restart; concurrent/chaos cases; documented qualification boundary (multi-host still unqualified until E13-style gate) |

---

## 9. Locked decisions and remaining open items

Locked by this plan after review (maintainers may override before
implementation, but the default is implementation-ready):

1. **Roles**: viewer/operator/admin read-only non-secret list/get; admin-only
   create/cancel (with handler-level admin checks and per-subrouter CSRF/auth
   middleware).
2. **TTL policy**: default 15–30 min, minimum 5 min, maximum 1 h ceiling;
   bootstrap certificate lifetime = invitation TTL + bounded clock skew.
3. **Bundle delivery/format**: strict versioned JSON consumed by compiled
   `chv-node-join`, with tarball/deb/rpm packaging and smoke tests as committed
   deliverables. Shell parsing of secrets is forbidden.
4. **Shared secret policy**: `jwt.secret`/shared console secret is excluded
   from bundles and joined-node configs; `AgentConfig`/agent startup must not
   auto-materialize `/etc/chv/jwt_secret` for join mode; console is explicitly
   unavailable/disabled on WebUI-joined nodes until ADR-029 §6.1 per-node
   console trust lands. Legacy `--jwt-secret-file` is an explicit out-of-band
   opt-in with warning, never sourced from a bundle.
5. **Advertise address**: required validated unicast `expected_advertise_addr`
   at invitation creation in the first UI slice; optional explicit
   `--advertise-addr` only when the chosen contract allows bundle omission;
   mismatch fails before token consumption/issuance.
6. **Re-enrollment**: schema supports `intent_kind = reenroll` for a later
   explicit guarded workflow; `intent_kind = new` refuses active/tombstoned
   ids in the transaction; removed/tombstoned ids are never reusable.
7. **Legacy route/tooling**: keep `POST /v1/nodes/enroll` behavior/response as
   documented recovery (optionally add a clearer alias later); legacy
   `/internal/bootstrap-token` stays loopback/edge-blocked, never used by
   WebUI, and gets a documented sunset/disable switch; script certs follow the
   explicit legacy compatibility cutoff in §5.6.
8. **Replay semantics**: recommend fail-closed refusal on consumed-token
   replay (current code behavior, no stored private keys); update
   `docs/specs/contracts/chv-cluster-api-v1.md` §3.4 to match unless
   maintainers design a secret-free idempotent response.
9. **Contract surface**: HTTP-JSON routes documented in
   `docs/specs/spec/webui-api-bff-spec.md`; do not add unserved RPCs to
   `proto/webui/webui-bff.proto` (additive `JoinNode` RPC in
   `proto/controlplane/control-plane-node.proto` only if ADR selects gRPC; else
   document HTTPS endpoint and tests).
10. **CLI shared-token one-liner (required)**: first server admin CLI
    `chvctl node join-token create|list|revoke`; shared join token is dedicated
    enrollment-only (never `jwt.secret`/steady-state), high-entropy/hashed/
    one-time-display, bounded TTL (default 30 min, max 1 h) and max uses,
    revocable/audited; node one-liner verifies CP TLS + release artifact then
    installs compute-node role and enrolls via token-only CSR (node-generated
    keypair, no bootstrap private key/bundle, console-disabled/no
    `/etc/chv/jwt_secret`); token via env/stdin/file, never URL/logs/audit/argv
    where avoidable; default max uses and exact one-liner artifact-serving/
    signature contract finalized in ADR/contract PR.

Still open for the ADR/contract PR (non-blocking if defaults are accepted):

- Exact marker encoding (dedicated X.509 extension vs unambiguous OU) and
  legacy unmarked-cert compatibility window/cutoff date.
- Exact concrete caps (max pending per node/cluster, per-actor rate limit,
  request-size/field limits) and retention period for invitation history.
- Whether invitation creation requires a free-text reason/confirmation note.
- Whether console-disabled is the permanent contract for WebUI-joined nodes
  until per-node console trust, or only the first-slice limitation.
- Active/passive replication rollout order for migration `0117` and whether
  existing legacy tokens remain enabled by default during the compatibility
  window.

## 10. File impact checklist (expected)

- Docs/contracts: new ADR, `docs/specs/contracts/chv-cluster-api-v1.md`,
  `docs/specs/component/webui.md`, `docs/specs/spec/webui-api-bff-spec.md`,
  `docs/DEPLOYMENT.md`, `docs/OPERATIONS.md`, `docs/runbooks/multi-host-pki.md`,
  `CHANGELOG.md`.
- Proto/generated: no unserved WebUI RPCs; `proto/webui/webui-bff.proto` only
  if the contract decision uses generated types; additive `JoinNode`/CSR
  messages in `proto/controlplane/control-plane-node.proto` if ADR selects gRPC
  (`gen/rust` regenerated).
- Store: `cmd/chv-controlplane/migrations/0117_*.sql`,
  `crates/chv-controlplane-store/src/node_enrollment.rs`,
  `bootstrap_tokens.rs`, `enrollment.rs`, `nodes.rs` (exports/tests),
  migration immutability fixture if applicable.
- Service: `crates/chv-controlplane-service/src/node_enrollment.rs`,
  `api/node_enrollment.rs`, `enrollment.rs`, `peer_identity.rs`,
  `server.rs`/API routing exports + token-only CSR enrollment endpoint;
  `cmd/chv-controlplane/src/bootstrap.rs`; `crates/chv-config/src/lib.rs` and
  `cmd/chv-agent/src/main.rs` for join-mode no-shared-secret / console-disabled
  config; `cmd/chvctl` join-token CLI commands.
- BFF: `crates/chv-webui-bff/src/audit.rs` (route mappings/redaction) and any
  shared router/state wiring needed; new API tests.
- UI: `ui/src/lib/bff/node-enrollment.ts` (or `nodes.ts` + `types.ts`,
  `endpoints.ts`), `ui/src/lib/components/nodes/AddHostModal.svelte` +
  helpers/PendingInvitations, `ui/src/routes/nodes/+page.svelte` (+ tests).
- Installer/packaging/CLI: `scripts/install.sh` (bundle + token/one-liner
  modes), new `cmd/chv-node-join` helper (bundle + token CSR mode), one-liner
  artifact-serving/verification path, Makefile/release tarball/`.deb`/`.rpm`
  manifests + smoke tests, offline contract tests/fixtures,
  `crates/chv-config/tests/role_install_configs.rs`.
- Evidence: `docs/evidence/...` nested lab record after implementation.

---

## 11. Validation commands by phase

```bash
# Store/service
cargo test -p chv-controlplane-store
cargo test -p chv-controlplane-service
cargo clippy -p chv-controlplane-store -p chv-controlplane-service --all-targets -- -D warnings

# BFF / CLI / join
cargo test -p chv-webui-bff
cargo test -p chv-controlplane-service --test peer_identity_enforcement
cargo test -p chvctl
cargo test -p chv-node-join
# installer/CLI contract tests (shell/python as added)

# UI (from ui/)
npm test -- --run
npm run check
npm run build

# Before declaring complete (repository gates)
cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
cargo build --workspace
make docs-check
```

---

## 12. Review-corrected findings summary (2026-12-29)

Three focused reviews (architecture/zero-downtime, security/trust boundary, and
implementation/installer/UX/contracts) were folded into this plan. The
blocking corrections are:

1. **Upgrade vs add-host separation**: migration `0117`, routes, and cert-class
   enforcement ship in a planned CP release restart; add-host itself never
   migrates, restarts, or uses offline SQLite. Documented in §3.5, §5.2,
   §7 Phase 0.5.
2. **Fresh-node-only join**: `install.sh` join mode must not call the existing
   reinstall teardown/network-delete path and must fail preflight on an
   existing CHV host; parse-only validation stays independent of bundle reads.
3. **No shared `jwt.secret`**: concrete config/agent contract for console-
   disabled join nodes with no `/etc/chv/jwt_secret` auto-materialization.
4. **Certificate classes and legacy certs**: concrete managed/bootstrap markers
   parsed from the leaf; managed-only steady-state/rotation/bootstrap-result;
   explicit bounded compatibility policy for unmarked legacy certs (which the
   marker does not retroactively protect).
5. **Canonical serials + immediate retirement**: handle OpenSSL binary/long
   serials, unified collision-free allocation, transaction-participating
   retirement/cancellation in `commit_enrollment`, synchronous checks not
   dependent on the 5 s revocation snapshot, cancellation works without a node
   row.
6. **Token/transaction correctness**: uniform intended-node/revoked checks for
   one-time and reusable tokens, node-aware preflight before issuance, active/
   tombstone guard inside the transaction (no active-row overwrite), persisted
   expiry/CAS unique-pending strategy, short SQL-only transactions with key
   minting outside locks, audit-ticket sharing, replay contract alignment.
7. **Bundle trust and strict validation**: include public node CA cert, verify
   CP server chain/SAN/EKU/time, separate CA trust domains, out-of-band server
   CA fingerprint, strict JSON schema/size/PEM/key-match checks, deterministic
   advertise address.
8. **Router/auth/audit/caps concrete**: explicit per-subrouter CSRF/auth
   middleware, GET reads/read-shaped audit classification, no-store on all
   outcomes, typed BFF error shape, runtime-state capability gate, concrete
   TTL/caps/rate limits, body-free redacted audit/error/log handling.
9. **Quorum/availability**: adding a node must not change the quorum
   denominator before healthy admission; ADR-030 amendment required (quorum is
   currently not implemented in code).
10. **Zero-interruption evidence**: PIDs/start times/`NRestarts` unchanged,
    continuous API/health/console probes, in-flight VM operation/console
    continuity, no existing config/cert/nginx rewrite, no long write-lock
    stall, fresh-node join refusal before teardown.
11. **CLI shared-token one-liner added as required scope**: first-server
    `chvctl node join-token create|list|revoke` + copyable one-liner; fresh
    node verifies CP TLS/release artifact, installs compute-node role, generates
    its keypair, and enrolls via token-only CSR `JoinNode` using a dedicated
    revocable shared join token (never `jwt.secret`/bootstrap key); bounded TTL/
    max uses/rate limits/audit/redaction; same zero-interruption, certificate,
    serial, transaction, and console/no-secret invariants as the WebUI flow.

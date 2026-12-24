# Issue #1208 design plan: streamed image upload through BFF to stord

**Status:** design plan (2026-12-24), awaiting maintainer decisions before coding.

**Baseline:** `f1cd078a` in worktree `/root/chv-open-issues-batch2-plan`
(`docs/open-issues-batch2-plan`). Relates to #1193 and #1050; source plan
`docs/plans/2026-12-22-vm-day2-operations-and-ergonomics-plan.md` §1.2 item 6
and §3 Phase D backlog (referenced by issue/PR link; not present in this
checkout).

This document changes no product code, proto, generated Rust, migration, or
qualification claim.

## 1. Goal and current gap

Today the WebUI "Local file" import tab does not upload bytes. It calls the
JSON `POST /v1/images/import` route with a fabricated
`file:///var/lib/chv/images/<name>` path and tells the operator to copy the
file manually (`ui/src/lib/components/storage/ImportImageModal.svelte:73-87`,
`crates/chv-webui-bff/src/handlers/images.rs::import_image`). The row is
metadata-only: `size_bytes` is NULL, `node_id` is NULL, and no bytes reach a
node.

Goal: replace the local-tab fake path with a real, authenticated, bounded
streaming upload:

`WebUI -> BFF multipart stream -> CP mutation adapter -> agent node RPC stream -> stord stream -> <stord runtime_dir>/images/<image_id>.qcow2`

The file must never be buffered whole in BFF, CP, or agent memory. stord
computes SHA-256 while writing, checks expected size/checksum and qcow2 magic,
writes a hidden temp file, and atomically publishes it only after verification.
The successful upload is registered in the existing `images` row with
`size_bytes`, `checksum`, `source_url`, `format`, `status`, and `node_id`.

Out of scope for this issue unless a maintainer folds it in:

- image replication/distribution to multiple nodes;
- reclaiming uploaded artifacts on `POST /v1/images/delete` (currently a DB
  soft delete only) — follow-up needed to avoid disk leaks;
- a new `chvctl image upload` CLI command;
- online resumable/chunk-retry across separate HTTP requests;
- raw image upload (v1 qualifies qcow2 only; remote JSON import is unchanged).

## 2. Current architecture constraints found in the code

- BFF (`chv-webui-bff`) is colocated with the control plane and owns operator
  JWT auth, CSRF, audit middleware, SQLite repositories, and the
  `MutationService` adapter (`AppState.mutations`). It has **no direct stord
  socket or per-node client** in `AppState`.
- Multi-node dispatch goes through CP `ControlPlaneMutationService` →
  `resolve_node_endpoint` / `NodeClientPool` → agent mTLS/UDS RPC → agent
  `StordClient` UDS `/run/chv/stord/api.sock` → stord.
- `NodeClient` currently uses bounded unary timeouts (`with_timeout`) that are
  unsuitable as a whole-upload deadline; an upload needs per-chunk/idle
  timeouts and cancellation, not the unary RPC timeout.
- Existing multipart precedent is `POST /v1/vms/import`
  (`crates/chv-webui-bff/src/handlers/imports.rs`): streams chunks to a temp
  file, checks qcow2 magic, caps at 100 GiB, and requires the multipart
  `x-csrf-token` marker (`csrf_middleware.rs`).
- `bffFetch` hard-codes JSON and a 30 s abort timeout, so image upload must use
  a dedicated multipart helper (XHR is the simplest way to get upload progress
  and cancellation) while preserving bearer/session-reset behavior.
- Existing `images` schema (`cmd/chv-controlplane/migrations/0007_images.sql`)
  already has `image_id`, `display_name`, `format`, `size_bytes`, `checksum`,
  `source_url`, `node_id`, `status`. No schema change is needed for the base
  upload path.
- `vms.rs::create_vm` resolves `images.source_url` to an absolute local path
  and ignores `node_id`; `templates.rs` resolves only bare absolute paths.
  Image bytes written on one node are node-local until replication exists.
- stord has a code-initialized SQLite store (`crates/chv-stord-core/src/store.rs`,
  `CREATE TABLE IF NOT EXISTS`, no CP migration) with durable pending/committed
  claim patterns, and local filesystem safety helpers (`rename_noreplace`,
  no-follow opens, `CopyTempGuard`, fsync, `statfs`) in
  `crates/chv-stord-backends/src/local.rs`.
- P7-5 reserves Core migration `0018_migration_destination_staging.sql` and CP
  migration `0108_core_managed_migration_orchestration.sql`; P7-6 reserves CP
  `0109_node_rehome_plans.sql` (Core `0019` only if truly required). P7-5 adds
  `ObserveVmCoreState` to `proto/controlplane/control-plane-node.proto`.
  This upload work must not edit those migrations or collide with P7-5/P7-6
  proto additions.

## 3. Blockers / decisions requiring maintainer approval

| # | Decision | Recommended choice | Why it matters |
|---|---|---|---|
| D1 | BFF-to-stord path | Add additive client-streaming routes BFF → CP `MutationService` → agent `ImageService.ImportImage` → stord `StorageService.ImportImage`. Do **not** give BFF a direct node/stord socket. | Matches multi-node authority, node identity, and existing pool/circuit-breaker boundaries. Direct BFF→stord would only work single-host and bypass agent identity. |
| D2 | Target node semantics | Require `node_id` on upload (UI selects a healthy node; preselect if only one). Store `node_id` on the image. Reject VM create/template create when an uploaded image's `node_id` differs from the selected placement node. | Artifacts are node-local; silently accepting a remote path would create VMs that fail node-side with "image not found". |
| D3 | Storage location | Store under `<stord runtime_dir>/images/<image_id>.qcow2`; return the absolute path and persist it as `source_url` (bare absolute path). Qualify v1 for local-backend nodes; non-local stord backends refuse typed. | Uses stord's existing filesystem safety boundary and makes existing `create_vm` path resolution work. Requires operators to understand node-local placement. |
| D4 | Checksum contract | Always require `expected_size_bytes`; stord always computes SHA-256 and stores/returns `sha256:<hex>`. `expected_sha256` is optional (UI accepts a pasted/known digest; server validates if supplied and deletes the temp on mismatch). Require it only if maintainers want client-side hashing before upload. | Browser SHA-256 of multi-GiB files without reading the whole file into memory needs extra JS chunking; optional expected checksum still gives full server-side integrity and mismatch cleanup. |
| D5 | Quota/ownership | Keep images cluster-scoped (no owner column). Enforce a hard per-request cap (reuse 100 GiB), a configurable global image-storage budget, and node disk headroom. If per-user image quota accounting is required, it needs a CP migration; reserve next free CP `0110_<name>.sql` after P7-5 `0108` / P7-6 `0109` (and next Core `0020_*` only if Core changes; none expected). Do not edit pinned migrations. | Avoids a schema migration for the base feature while still bounding disk use honestly. |
| D6 | Legacy local tab | Replace local tab's fake-path registration with real upload; keep JSON `POST /v1/images/import` for remote URLs/source-path registration and `chvctl` compatibility. | Additive route; no breaking change to existing clients/tests. |
| D7 | Proto coordination with P7-5/P7-6 | Add a new `ImageService` in `control-plane-node.proto` (rather than another method on `LifecycleService`) and append its messages at the end; append stord messages/RPC at the end of `chv-stord-api.proto`. Rebase onto P7-5/P7-6 and regenerate `gen/rust` via workspace build. | Avoids tag/RPC collisions with `ObserveVmCoreState` and future P7-6 additions while staying additive. |
| D8 | Artifact delete/reclaim | Defer image-artifact deletion on `images/delete` to a follow-up unless required in this issue. | Upload should not silently leak unbounded disk; explicit decision needed on stord delete RPC ordering/idempotency. |

If any decision differs from the recommendation above, stop and update this
plan before implementation.

## 4. Design

### 4.1 End-to-end streaming flow

1. Operator submits multipart `POST /v1/images/upload` from the WebUI.
2. BFF authenticates/authorizes (operator or admin), validates metadata before
   accepting the file part, checks node existence/not-removed, checks request
   cap and admission quota/global budget, and mints the image/operation ids.
3. BFF streams each multipart `file` chunk into a bounded channel (for example
   1 MiB chunks, bounded queue for backpressure) passed to
   `MutationService::upload_image`.
4. CP resolves the node endpoint through `resolve_node_endpoint` and the
   existing node client pool, then opens a client-streaming `ImageService`
   RPC to the agent with node identity metadata.
5. Agent checks the RPC targets this node and its local backend class, opens a
   client-streaming `StordClient::import_image` RPC to stord, and relays chunks
   with backpressure. Cancellation/drop propagates and stops the stream.
6. stord validates start metadata, creates a hidden temp file, verifies magic,
   enforces size/headroom, hashes chunks, fsyncs, atomically renames to the
   final path, and commits the durable claim. It returns path/size/digest.
7. BFF inserts the `images` row and commits the pre-minted audit outbox row in
   one SQLite transaction, then returns the response. No bytes are persisted
   in BFF `agent_runtime_dir`.

The BFF route must use idle/progress timeouts (for example no new chunk for
60 s) and bounded chunk sizes, not the existing short unary dispatch timeout.
HTTP body limits must not buffer the whole multipart body; the handler enforces
the byte cap while streaming.

### 4.2 Additive proto contracts (no breaking changes)

`proto/node/chv-stord-api.proto` — append to `StorageService`:

- `rpc ImportImage(stream ImportImageRequest) returns (ImportImageResponse);`
- New messages with reserved/unused new field tags only, approximately:
  - `ImportImageRequest { oneof payload { ImportImageStart start = 1; bytes chunk = 2; ImportImageFinish finish = 3; } }`
  - `ImportImageStart { Meta meta = 1; string image_id = 2; string format = 3; uint64 expected_size_bytes = 4; string expected_sha256 = 5; }`
  - `ImportImageFinish { uint64 total_size_bytes = 1; }`
  - `ImportImageResponse { Result result = 1; string image_id = 2; string format = 3; uint64 size_bytes = 4; string sha256 = 5; string absolute_path = 6; bool replayed = 7; }`

`proto/controlplane/control-plane-node.proto` — add a separate service (not a
new `LifecycleService` method) extending the agent surface:

- `service ImageService { rpc ImportImage(stream ImportImageRequest) returns (ImportImageResponse); }`
- Messages carry `RequestMeta meta`, `node_id`, `image_id`, `format`,
  `expected_size_bytes`, `expected_sha256`, and chunk/finish payloads; append
  at the end of the file with unique names/tags. Do not touch P7-5's
  `ObserveVmCoreState` or P7-6 additions.

After proto edits run `cargo build --workspace` (or the affected package build
that invokes `tonic-prost-build`) and commit the regenerated `/gen/rust`
output. Never hand-edit `gen/rust`.

### 4.3 stord handler/backend changes

Add a dedicated image-import module (or handler section) in
`crates/chv-stord-core`:

- **Validation / safe naming:** require non-empty safe `operation_id`
  (`meta.operation_id`, bounded) and `image_id` as a single safe path component
  with a strict charset/length (server-minted UUID/hex; never trust a client
  filename or display name for paths). `format` must be `qcow2`; validate
  `expected_size_bytes > 0` and `<=` configured cap (100 GiB); normalize and
  validate optional `expected_sha256` as exactly 64 hex characters.
- **Path and backend safety:** root is `<runtime_dir>/images`; create with
  restrictive mode and no-follow/allowlist checks, temp is a hidden
  `.upload-<image_id>-<operation_id>.part` in the same directory. Refuse
  non-local stord backend nodes (D3) before touching the filesystem.
- **Format validation:** require the first bytes to start with qcow2 magic
  `QFI\xfb`; too-short file or wrong magic returns `INVALID_IMAGE_FORMAT` and
  removes the temp. This matches the existing VM import contract.
- **Chunk protocol:** require `start` first, then non-empty bounded `chunk`
  messages, then exactly one `finish`. Reject/stop on bytes exceeding
  `expected_size_bytes`, early/late chunks, missing finish, or stream close
  without finish. Hash chunks incrementally with SHA-256 and write to the temp
  with `write_all`/backpressure.
- **Disk headroom / quota:** before writing, check `statvfs` available bytes on
  the images directory and require `expected_size_bytes + reserve` (configurable
  reserve; default 1 GiB or 5% as approved). Map `ENOSPC`/`EDQUOT` to typed
  `RESOURCE_EXHAUSTED`/`QUOTA_EXCEEDED`. Also enforce the BFF-configurable
  global image-storage budget against existing active image rows.
- **Atomic publish:** on finish verify actual size == expected size; if
  expected digest was supplied and computed digest differs, return
  `IMAGE_CHECKSUM_MISMATCH` and delete temp; sync file, set content permissions,
  use `rename_noreplace` (RENAME_NOREPLACE) to final path, fsync image and
  parent directories. A drop/error guard removes the temp on cancellation,
  client disconnect, timeout, panic unwind, or error branch; pending temps are
  never exposed under the final path.
- **Collision and idempotency:** add code-initialized durable
  `image_import_claims` rows in `SessionStore` keyed by `operation_id` (no CP
  migration). Store `image_id`, canonical parameter digest (format, expected
  size/checksum), final path, computed digest, state (`pending`/`committed`),
  timestamps; committed claims retained 7 days, pending never pruned. Same
  operation + same parameters replays the committed response
  (`replayed=true`); different parameters for the same operation conflict;
  different operation for an existing `image_id`/final path returns
  `ALREADY_EXISTS` and never overwrites. Pending replay probes final/temp and
  fails closed or adopts only with exact identity/size/digest evidence.
- **Errors/metrics/logging:** return in-band `Result` codes (`INVALID_ARGUMENT`,
  `ALREADY_EXISTS`, `IMAGE_CHECKSUM_MISMATCH`, `IMAGE_SIZE_MISMATCH`,
  `INVALID_IMAGE_FORMAT`, `INSUFFICIENT_STORAGE`, `QUOTA_EXCEEDED`,
  `UPLOAD_CANCELLED`) and trace with `tracing`; no `println!`. Reuse/extend
  `local.rs` helpers (`rename_noreplace`, statfs, temp guard) rather than
  duplicating unsafe code.

Agent-side `StordClient::import_image` relays chunks with cancellation; the new
`ImageService` implementation enforces node target identity and local backend
class like existing lifecycle handlers. Old agents/stord without the RPC return
`UNIMPLEMENTED`, mapped to a typed `FEATURE_UNAVAILABLE`/501 rather than a
generic 500.

### 4.4 BFF route, multipart limits, authz, audit, response

- **Route:** additive `POST /v1/images/upload` in operator router
  (`router.rs`), handler in `handlers/images.rs` (or a small
  `handlers/image_upload.rs`), using existing `BearerToken` +
  `require_operator_or_admin`; viewer/anonymous forbidden. Multipart requires
  the existing non-empty `x-csrf-token` header; JSON route remains unchanged.
- **Multipart fields:** require `node_id`, `name` (validated with existing
  `is_valid_display_name`), `expected_size_bytes` (u64, 1..=cap), `format`
  (`qcow2` only), and the streamed `file` part. Optional `os`, `architecture`,
  `expected_sha256` (accept `sha256:<hex>` or 64 hex), `idempotency_key`.
  Metadata fields must precede `file`; reject file-first requests rather than
  spooling unknown metadata. Unknown fields are ignored or rejected per existing
  multipart convention.
- **Ids and replay:** without a client key, mints a random safe `image_id` and
  operation id. With a validated `idempotency_key` (8–128 safe chars), derive a
  deterministic `image_id` from the key so a retry after a lost response reuses
  the same image id/operation claim; differing metadata for the same key is a
  409 conflict. If the BFF DB row is missing after a stord commit, a retry can
  re-adopt the replay response and insert the row.
- **Streaming and limits:** read `Multipart` field chunks directly into a
  bounded channel; reject as soon as bytes exceed `expected_size_bytes` or the
  100 GiB cap; on early disconnect/error drop the sender so CP/agent/stord
  cancel and clean the temp. Do not use the 30 s JSON helper or buffer the
  whole body.
- **Node/DB:** verify node exists and is not removed (`removed_at IS NULL`),
  preferably healthy; insert `images` row after stord success with
  `source_url` = returned absolute path (canonical bare path), `size_bytes`,
  `checksum = sha256:<hex>`, `format = qcow2`, `node_id`, `status='available'`,
  preserving existing display/os/version mapping. Commit `AuditTicket` in the
  same transaction and invalidate `images:`/overview cache; on failure ensure
  `ticket.set_resource("image", image_id)` is set early and do not leave a
  partial row. Add `/v1/images/upload` classification (`image.upload`, resource
  `image`) to `audit.rs` so unknown-mutation fail-closed and audit-outbox
  semantics hold.
- **Response shape:** keep existing fields for compatibility and add explicit
  upload fields, for example:
  `{ image_id, name, source_url, format, status, size_bytes, checksum, sha256, node_id, operation_id, replayed }`.
- **Error mapping:** 400 for invalid metadata/magic/size mismatch; 401/403
  auth/role/CSRF; 409 idempotency/image collision; 413 size cap; 422 quota or
  checksum mismatch (`IMAGE_CHECKSUM_MISMATCH`); 501/503 unsupported old node
  or node unavailable; cancellation recorded as aborted request (no partial
  row/artifact). Ensure response errors are JSON `{message, code}` like other
  BFF errors.

### 4.5 Migrations

No Core or CP SQL migration is required for the base design: `images` already
has the needed columns, stord claims are auto-initialized in its SQLite store,
and the agent/CP proto additions are additive. Never edit
`cmd/chv-controlplane/migrations/0107_node_feature_capabilities.sql` or any
pinned fixture; do not touch P7-5/P7-6 reserved slots.

If maintainers choose per-user image quota ownership (D5), reserve the next
free CP migration after P7-5/P7-6: `0110_<name>.sql` (Core next `0020_*` only
if Core is also changed; none expected), register it normally and update
`tests/fixtures/immutable-migrations.sha256` as required.

### 4.6 UI upload UX

- Extend `ui/src/lib/bff/types.ts`/`endpoints.ts`/`images.ts` with
  `uploadImage` using `FormData` and XMLHttpRequest/fetch streaming helper
  (Authorization bearer + `x-csrf-token` marker, no 30 s JSON timeout) exposing
  progress (`loaded/total`), abort (`abort()`), parsed BFF error `{message,
  code}`, and session-reset behavior matching `bffFetch`.
- In `ImportImageModal.svelte` local tab:
  - replace fake-path submit with real `uploadImage`;
  - add target node selector (healthy/non-removed nodes; preselect if one),
    show node-local placement warning;
  - use `File.size` as required `expected_size_bytes`; optional expected
    SHA-256 input; restrict/validate qcow2 content and update helper text;
  - display progress bar/percentage/phase (`Uploading`, `Verifying`,
    `Finalizing`), disable duplicate submit, allow Cancel via abort, and show
    actionable errors (size cap, checksum mismatch, node unavailable,
    unsupported node, quota/disk full, cancellation). On success close/reset and
    refresh `images:` through `mutateWithRefresh` (keep existing mutation
    pattern); do not use `refreshAll()` directly.
- Keep components under ~300 lines (split local upload form/progress into
  `components/storage/LocalImageUpload.svelte` or similar if needed); satisfy
  `npm run check:size`.

## 5. Work packages and files expected to change

| WP | Files (bounded) | Result |
|---|---|---|
| 1 Proto/regeneration | `proto/node/chv-stord-api.proto`, `proto/controlplane/control-plane-node.proto`, generated `gen/rust/...` via `cargo build --workspace` | Additive streaming RPCs/messages, no P7-5/P7-6 conflicts |
| 2 stord | `crates/chv-stord-core/src/{handlers.rs,store.rs,server.rs,lib.rs}` + new image-import module; reuse helpers in `crates/chv-stord-backends/src/local.rs` | Streaming temp/verify/atomic publish, claims, headroom, cancellation cleanup |
| 3 agent | `crates/chv-agent-core/src/{daemon_clients.rs,agent_server.rs}` (+ service registration) | `ImageService` target/backend checks, stord stream relay/cancellation |
| 4 CP/BFF wire | `crates/chv-webui-bff/src/mutations.rs` (default trait method for test doubles), `crates/chv-controlplane-service/src/{bff_mutations.rs,node_client.rs}`, BFF `handlers/images.rs` (or new handler), `router.rs`, `audit.rs`, `error.rs` | Streamed route, authz/audit, node dispatch, error/response mapping, DB row |
| 5 UI | `ui/src/lib/bff/{types.ts,endpoints.ts,images.ts}`, `ui/src/routes/images/+page.svelte` (node data if needed), `ui/src/lib/components/storage/ImportImageModal.svelte` (+ split component) | Real upload UX, progress/cancel/errors, node selector |
| 6 Placement safety | `crates/chv-webui-bff/src/handlers/vms.rs`, `templates.rs` | Enforce uploaded image `node_id` matches placement node, or explicit typed refusal until replication exists |

## 6. Tests and validation gates

### Required tests

- **stord unit/integration:** successful streamed qcow2 upload (magic check,
  hash, temp removed, final path/parent fsynced, response fields); checksum
  mismatch cleanup; size mismatch/overflow/too-short/zero; bad magic/format;
  unsafe image/operation ids and traversal attempts; chunk protocol violations;
  cancellation/stream drop cleans temp; idempotent same-operation replay and
  different-parameter/duplicate-path conflicts; pending/committed durable claims
  and retention; disk headroom refusal (injected statfs) and ENOSPC cleanup;
  non-local backend refusal; SessionStore claim tests.
- **agent/CP:** new `ImageService` forwards chunks without buffering, enforces
  target node identity and local backend; cancellation propagates; stord error
  mapping; old/unsupported RPC returns typed `UNIMPLEMENTED`; CP resolves node
  endpoint/pool and bypasses short unary timeout; node unavailable typed.
- **BFF integration (`crates/chv-webui-bff/tests/image_upload.rs`):** operator
  success with response/DB/audit assertions (`source_url`, checksum, size,
  node_id, `images:` invalidation); viewer/anon denied; multipart missing
  `x-csrf-token` rejected; invalid name/size/format/checksum/node; streaming
  overflow/disconnect cleanup; checksum/size mismatch mapped JSON code; quota/
  disk-full mapping; idempotency replay/conflict; existing
  `image_import_resolution.rs` and JSON import tests unchanged; VM create
  placement-node mismatch refusal; audit rows on success/failure/role denial.
- **UI:** helper tests for FormData fields/headers/progress/abort/error parsing
  and modal/local-upload component tests for progress, cancel, error mapping,
  disabled submit, and `mutateWithRefresh` success path; verify component size
  check. If a BFF behavior is hard to mock in jsdom, keep the network contract
  covered by BFF integration tests and assert UI state transitions/error copy.

### Commands

```bash
# Proto/generated code + targeted checks
cargo build --workspace
cargo check -p chv-stord-core -p chv-agent-core -p chv-controlplane-service -p chv-webui-bff
cargo nextest run -p chv-stord-core -p chv-agent-core -p chv-controlplane-service -p chv-webui-bff --no-fail-fast
cargo clippy -p chv-stord-core -p chv-agent-core -p chv-controlplane-service -p chv-webui-bff --all-targets -- -D warnings

# UI
cd ui && npm install && npm run check && npm test && npm run build

# Final repository quality gate before declaring complete
cargo fmt --all -- --check
cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
cargo clippy --workspace -- -D warnings
git diff --check
```

No migration fixture update is expected; if a migration is added per D5, run
the migration immutability test and pin the new migration as required.

## 7. High-risk disclosure, rollback, and non-claims

- **High-risk disclosure (required in PR per CONTRIBUTING.md):** new streaming
  data path across BFF/CP/agent/stord, authenticated filesystem write/rename,
  disk-exhaustion/quota enforcement, and node-placement authority. PR must link
  the stord/agent/CP/BFF/UI test evidence above and disclose timeout,
  cancellation, crash-window, and node-local artifact limitations.
- **Rollback:** additive proto RPC/service, new route, and additive UI behavior
  only; no migration and no change to JSON import/delete or existing VM import.
  Reverting the PR removes the route/streaming changes; old nodes return typed
  unsupported; already uploaded artifacts remain on disk and need follow-up
  cleanup/reclaim. Feature can be kept behind a default-off capability/rollout
  if maintainers want staged enablement, but no production qualification is
  claimed by this plan.
- **Non-claims:** no multi-node image replication, no resumable upload, no
  per-user image quota accounting unless D5 is changed, no artifact deletion on
  image delete (unless D8 changes), no raw-format upload, no KVM/lab/release
  qualification, and no closure of #1050/legacy authority work.

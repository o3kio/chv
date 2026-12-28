# Issue #1208 implementation plan: streamed image upload and reclaim

**Status:** bounded implementation plan for Wave 8 Lane L8 (approved D1–D8).
**Baseline:** rebased onto `origin/main@85b1e98d`, worktree
`/tmp/opencode/chv-wave8-1208`, branch `feat/1208-streamed-image-upload`.
**Relates to:** #1193, #1050.

## 1. Goal and bounded scope

Replace the WebUI local-file fake-path registration with a real, authenticated,
bounded streaming upload:

`WebUI -> BFF multipart stream -> CP MutationService -> agent ImageService.ImportImage -> stord StorageService.ImportImage -> <stord runtime_dir>/images/<image_id>.qcow2`

Bytes are never buffered whole in BFF, CP, agent, or stord memory. stord writes
a hidden temp in the same directory, verifies qcow2 magic, exact
`expected_size_bytes`, and SHA-256 (optional `expected_sha256`), fsyncs, then
atomically publishes with `RENAME_NOREPLACE` to a server-minted safe name. The
server always computes `sha256:<hex>`. Metadata is persisted in the existing
`images` row (`size_bytes`, `checksum`, `source_url` = bare absolute runtime
path, `format`, `status`, `node_id`).

v1 bounds: local stord backend only; qcow2 only; `node_id` required; uploads
are node-local (no replication); no resumable/multi-request upload; no raw
upload; global cluster-scoped storage budget plus per-request 100 GiB cap and
node disk headroom; in-flight reservations on the CP adapter. JSON
`POST /v1/images/import` remains for remote URLs/source-path/admin/chvctl
registration and is labelled advanced/admin in the UI. Uploaded-image delete
refuses referenced images and reclaims the node-local artifact through the same
BFF -> CP -> agent -> stord path with durable idempotent claims. Callers may
supply an optional `Idempotency-Key` (matching multipart `idempotency_key` or
JSON `idempotency_key` field) so retries replay committed upload/delete
metadata instead of creating or reclaiming twice; the UI generates stable keys
for unchanged upload and delete retries.

Out of scope: cross-node image replication, resumable chunk retry, per-user
image quota ownership (would require a new CP migration), raw upload, new
`chvctl image upload` command, capability-token enablement/advertisement, or
release qualification claims.

## 2. Confirmed baseline constraints

- **No migration required.** `cmd/chv-controlplane/migrations/0007_images.sql`
  already has `image_id, display_name, image_type, format, size_bytes,
  checksum, source_url, os, version, usage_count, status, node_id, created_at,
  updated_at`. Legacy/admin JSON rows may keep `node_id = NULL` and remain
  metadata-only deletable. stord claims are code-initialized in its existing
  SQLite `SessionStore` (no CP/Core migration). L7 owns Core `0020`/CP `0116`;
  this work creates no migration and edits no pinned migration/fixture.
- BFF has no direct stord socket. Dispatch stays BFF -> CP
  `MutationService` -> `resolve_node_endpoint`/`NodeClientPool` -> agent mTLS/UDS
  -> `StordClient` UDS.
- `NodeClient` currently builds tonic clients from one channel with a 30 s
  unary timeout. Streaming image RPCs must use a dedicated no-whole-deadline
  channel path; cancellation and idle/progress bounds are enforced per stage.
- References to check before reclaim: `images.usage_count`,
  `vm_desired_state.image_ref`, `vm_templates.image_id`, active
  `image_boot_sets.image_id`.
- D2 placement: `vms.rs::create_vm` and `templates.rs` clone/create path select
  placement node; uploaded image `node_id` must match placement node or fail
  with typed `IMAGE_NODE_MISMATCH` (409). `node_id = NULL` legacy/admin rows
  keep existing behavior.
- `chv-stord-backends` local helpers (`rename_noreplace`, statfs capacity
  probe) are reused/exposed rather than duplicated. The production backend is
  erased to `Box<dyn StorageBackend>`; any capability helper must forward.
- Multipart precedent is `POST /v1/vms/import`; CSRF middleware requires the
  non-empty `x-csrf-token` shape for multipart mutations, and BFF auth remains
  `BearerToken` + `require_operator_or_admin`.

## 3. Approved decisions (D1–D8)

D1 client-streaming BFF -> CP -> agent -> stord, no BFF->stord socket.
D2 require and store `node_id`; reject VM/template placement mismatch.
D3 `<stord runtime_dir>/images/<image_id>.qcow2`, bare absolute `source_url`,
local backend only.
D4 always require `expected_size_bytes`; always compute SHA-256; optional
`expected_sha256`; verified mismatch cleans temp.
D5 cluster-scoped images, 100 GiB per-request cap, configurable global budget,
node disk headroom, in-flight reservations. No migration.
D6 replace UI local tab with real upload; preserve JSON import for
remote/admin/chvctl.
D7 separate agent `ImageService`, append stord RPC/messages and CP service/
messages additively at file tails; regenerate `gen/rust` via workspace build.
D8 implement minimal safe delete/reclaim now: refuse referenced images;
idempotent stord delete with durable delete claim; budget updates on delete.

## 4. Protocol, timeouts, cancellation, backpressure

### 4.1 Additive proto

`proto/node/chv-stord-api.proto` — append to `StorageService`:

- `rpc ImportImage(stream ImportImageRequest) returns (ImportImageResponse);`
- `rpc DeleteImage(DeleteImageRequest) returns (DeleteImageResponse);`
- Appended messages: `ImportImageStart { Meta meta=1; string image_id=2;
  string format=3; uint64 expected_size_bytes=4; string expected_sha256=5; }`,
  `ImportImageFinish { uint64 total_size_bytes=1; }`,
  `ImportImageRequest { oneof payload { ImportImageStart start=1; bytes
  chunk=2; ImportImageFinish finish=3; } }`,
  `ImportImageResponse { Result result=1; string image_id=2; string format=3;
  uint64 size_bytes=4; string sha256=5; string absolute_path=6; bool
  replayed=7; }`, `DeleteImageRequest { Meta meta=1; string image_id=2; }`,
  `DeleteImageResponse { Result result=1; string image_id=2; bool existed=3;
  bool deleted=4; bool replayed=5; string absolute_path=6; }`.

`proto/controlplane/control-plane-node.proto` — append at tail:

- `service ImageService { rpc ImportImage(stream ImageUploadRequest) returns
  (ImageUploadResponse); rpc DeleteImage(ImageDeleteRequest) returns
  (ImageDeleteResponse); }`
- Appended messages: `ImageUploadStart { RequestMeta meta=1; string node_id=2;
  string image_id=3; string format=4; uint64 expected_size_bytes=5; string
  expected_sha256=6; }`, `ImageUploadFinish { uint64 total_size_bytes=1; }`,
  `ImageUploadRequest { oneof payload { ImageUploadStart start=1; bytes
  chunk=2; ImageUploadFinish finish=3; } }`, `ImageUploadResponse {
  ResultMeta result=1; string image_id=2; string format=3; uint64
  size_bytes=4; string sha256=5; string absolute_path=6; bool replayed=7; }`,
  `ImageDeleteRequest { RequestMeta meta=1; string node_id=2; string
  image_id=3; }`, `ImageDeleteResponse { ResultMeta result=1; string
  image_id=2; bool existed=3; bool deleted=4; bool replayed=5; string
  absolute_path=6; }`.

Regenerate with `cargo build --workspace`; never hand-edit `gen/rust`.
`buf` availability is checked and recorded; if absent, workspace codegen plus
proto tests/checks are the available gate.

### 4.2 Streaming bounds, cancellation, idempotency and crash semantics

- HTTP multipart metadata fields are bounded and must precede `file`; unknown
  fields are ignored only before `file`, oversized metadata rejected. The
  `/v1/images/upload` route overrides Axum's default 2 MiB body limit with a
  route-scoped `DefaultBodyLimit` of the 100 GiB payload cap plus 16 MiB
  multipart overhead; the handler still enforces exact streamed byte and field
  bounds.
- Multipart file chunks are forwarded over a bounded channel (capacity 4,
  <= 1 MiB chunks preferred, stord enforces <= 8 MiB per chunk). Zero-length
  chunks are skipped safely; stream without exact `start`, one `finish`, chunks
  between is a protocol error. Exceeding expected size fails immediately.
- Idle/progress timeout: 60 s waiting for multipart metadata/chunk bytes,
  60 s idle on agent/stord incoming stream, no fixed whole-upload deadline.
- Cancellation/disconnect drops the channel sender; CP/agent stream closes
  without `finish`; stord closes and its temp guard unlinks the hidden temp.
  Both BFF->CP and CP/agent relays drain the request stream to end-of-stream
  after `Finish` and reject/record any trailing message or post-Finish stream
  error (CP and agent also emit a duplicate-Finish sentinel so stord refuses
  the stream). An upload task guard reconciles an early handler error or
  cancellation by reclaiming a control-plane-published artifact and releasing
  the reservation only after confirmed absence.
- The CP in-flight budget reservation stays counted across the BFF metadata
  commit window after a successful upload result and is released through the
  default trait method `release_image_upload` only after the BFF commits its
  metadata/audit transaction, or after validated cleanup confirms the artifact
  is absent (`deleted || !existed`). Pre-result errors and invalid CP results
  release immediately. Both BFF and CP validate result identity, format, exact
  size, canonical lowercase `sha256:<64 hex>`, expected digest, and a safe
  absolute runtime path ending `<image_id>.qcow2` (delete results validate
  identity/path too).
- stord import claims are validated before claiming and aborted on every
  pre-publish failure, cancellation, or dropped future; a publish disarm keeps
  pending evidence only for the genuine post-publish crash window. Pending
  import/delete claims bounded older than 24 h are pruned alongside committed
  retention so abandoned rows cannot poison ids forever.
- Delete snapshots and claims the image in a short SQLite write transaction
  (`status='deleting'`, optional durable `Running` idempotency row), releases
  the lock for the CP RPC, then re-reads identity/status/references under a
  second short transaction before soft-delete and audit commit; failures roll
  back status and delete only that operation's Running claim. VM and template
  creation re-read image status/node inside their own write transactions and
  refuse `deleted`/`deleting` rows. stord delete durably records an
  `artifact_removed` marker before the final claim commit so crash replay
  reports truthful deletion without unlinking again.
- Optional caller idempotency keys are 1–128 ASCII `[A-Za-z0-9._-]`, excluding
  `.`/`..`; header and field must agree. Upload rows are namespaced
  `image-upload:<key>` with a request fingerprint and replay committed metadata;
  delete rows are `image-delete:<key>` keyed by image id and replay through the
  original CP/stord operation id. Key reuse for another request or a non-success
  row returns 409 `IDEMPOTENCY_CONFLICT`; a live delete claim returns 409
  `IDEMPOTENCY_IN_PROGRESS`. Concurrent same-key uploads race at the final
  transaction; the loser reclaims its own artifact and replays the winner.
- BFF maps request/stream errors to JSON `{message, code}`. Old
  agent/node/stord `UNIMPLEMENTED` maps to HTTP 501 `FEATURE_UNAVAILABLE`;
  unavailable node maps 503 `NODE_UNAVAILABLE`.

## 5. Implementation packages

| WP | Files | Result |
|---|---|---|
| 1 Proto | `proto/node/chv-stord-api.proto`, `proto/controlplane/control-plane-node.proto`, generated `gen/rust/...` | additive RPCs/messages |
| 2 stord | `crates/chv-stord-backends/src/local.rs` (expose helpers), `crates/chv-stord-core/src/{store.rs,handlers.rs,image.rs,lib.rs}` | safe streaming temp/verify/publish, claims, statfs headroom, delete/reclaim idempotence, tests |
| 3 agent | `crates/chv-agent-core/src/{daemon_clients.rs,agent_server.rs}` | `ImageService` target/backend checks, stream relay, typed old-node mapping, tests |
| 4 CP | `crates/chv-webui-bff/src/{mutations.rs,error.rs}` shared request/response types; `crates/chv-controlplane-service/src/{lifecycle.rs,node_client.rs,bff_mutations.rs}` | node dispatch, no short unary deadline, budget + in-flight reservation, delete relay, typed errors |
| 5 BFF | `crates/chv-webui-bff/src/{router.rs,audit.rs,mutations.rs,handlers/images.rs}`, `crates/chv-webui-bff/tests/image_upload_routes.rs`, D2 placement in `handlers/{vms.rs,templates.rs}` | `POST /v1/images/upload`, multipart streaming, authz/CSRF/audit, DB row, delete reference checks/reclaim, D2 placement |
| 6 UI | `ui/src/lib/bff/{client.ts,types.ts,endpoints.ts,images.ts,images.test.ts}`, `ui/src/lib/components/storage/{ImportImageModal.svelte,LocalImageUpload.svelte,AdminImageImportForm.svelte,ImportImageModal.test.ts,upload-idempotency.ts}`, `ui/src/routes/images/{+page.svelte,+page.ts}` | real upload progress/cancel/node selector/errors, stable upload/delete retry keys, advanced JSON import label, truthful delete outcome/refusal |

Shared-file note for parallel L7: `router.rs`, `audit.rs`, and image UI files
are touched only for the isolated `/v1/images/upload` route/classification and
upload/delete UX; report these as shared if L7 also changes them.

## 6. Required tests and evidence gates

- Proto/generated compile and message/field validation; `buf lint` and
  `buf breaking --against origin/main,subdir=proto`.
- stord: successful qcow2 stream (magic/hash/exact size/final path/temp cleanup
  /response); bad magic/format, zero/unknown/oversized size, wrong size,
  checksum mismatch (optional and supplied), chunk protocol violations,
  trailing message/duplicate Finish/post-Finish error refusal, unsafe
  IDs/traversal, cancellation/drop temp cleanup, pre-publish claim abort and
  retry, stale pending import/delete expiry, non-local backend/claim-store
  refusal, headroom refusal, replay/different-params/duplicate-path conflicts,
  durable pending/committed claims and retention, stord delete
  idempotence/replay/restart convergence/crash between unlink and commit
  marker, stale pending delete reclaim, temp never visible under final path.
- agent/CP: target node identity refusal, stord error mapping, cancellation
  propagation, streaming forwards, relay drain/trailing-message rejection,
  old-agent UNIMPLEMENTED -> typed `FEATURE_UNAVAILABLE`/501, node unavailable,
  budget/in-flight accounting retained across BFF window and released after
  explicit release or validated failure, result validation, old-node 501,
  delete relay/result path validation.
- BFF: operator upload success response/DB/audit/cache; multipart body > Axum
  default 2 MiB through real router; viewer/anon denied; missing CSRF rejected;
  invalid name/size/format/digest/node; file-first rejected; oversized/overflow/
  disconnect cleanup; invalid CP upload result and cleanup confirmation
  reconciliation; early-error/cancellation reclaim; idempotency key validation/
  header-field agreement/replay/conflict/in-progress/concurrent upload loser
  reclaim/delete replay/delete failure claim rollback; checksum/size/disk/quota
  mappings; JSON import compatibility preserved; D2 VM and template placement
  mismatch refusal plus in-transaction `deleted`/`deleting` refusal; reference-
  protected delete including NULL/empty VM/template refs; delete revalidation
  race rollback; delete invalid CP result path/identity rollback; delete
  artifact reclaim/refusal; audit rows success/failure/role denial.
- UI: upload helper FormData/headers/progress/abort/error parsing and
  idempotency header/field ordering; delete key header/body; modal/node
  selector/local upload progress/cancel/disabled/error/stable retry key states;
  deletion refusal/outcome; component size check.
- Full gates before readiness claim:
  `cargo nextest run --workspace --no-fail-fast`,
  `cargo test --workspace --doc`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo build --workspace`, `cargo fmt --all -- --check`,
  `cd ui && npm run check && npm test && npm run build`, docs checks.

No migration fixture change is expected. Do not edit `CHANGELOG.md`,
`Cargo.lock`, `ui/package-lock.json`, historical migrations/hashes, or
hand-edit generated Rust.

## 7. High-risk disclosure, rollback, non-claims

**High-risk disclosure (required in PR per CONTRIBUTING.md):** new streaming
data path across BFF/CP/agent/stord; authenticated filesystem write/rename and
safe delete/reclaim; storage budget/quota/headroom and in-flight reservation
accounting; node-placement authority refusal for VM/template creation. PR must
link bounded test evidence and disclose timeout, cancellation, crash-window
(pending stord claim/dangling final artifact), and node-local artifact
limitations. Full-stack/preflight evidence must be linked before claiming
readiness; if only unit/integration tests ran, record the exact gap and keep
#1208 open.

**Rollback:** additive proto service/RPCs, additive route/UI and default
fail-closed trait methods only; no migration; JSON import and metadata-only
delete remain compatible. Reverting removes the route/streaming surface; old
nodes return typed 501; already uploaded node-local artifacts remain on disk
and are reclaimed through the delete path or follow-up cleanup. No capability
token enablement/advertisement or release-status change.

**Non-claims:** no multi-node replication, no resumable upload, no per-user
image quota accounting, no raw upload, no KVM/lab/release qualification, and
no closure of #1050/legacy authority work.

## 8. Implementation evidence (2026-12-28)

Bounded lane evidence collected in `/tmp/opencode/chv-wave8-1208` on branch
`feat/1208-streamed-image-upload` (rebased onto `origin/main@85b1e98d`,
uncommitted fix round until the signed commit):

- **Proto:** additive edits only at file tails; workspace build regenerated
  Rust. `buf 1.76.0` `lint` exit 0 and
  `breaking proto --against '.git#branch=main,subdir=proto'` exit 0.
- **stord (`chv-stord-core`):** `image::tests` 15/15 passed covering valid
  upload/mode/digest/replay/conflicts, unsafe ids/traversal/parameters,
  message/chunk/trailing-message violations, magic/size/SHA-256 mismatch,
  pre-publish claim abort and retry, dropped-future claim abort, stale pending
  import/delete expiry, ambiguous post-publish adoption rules, local-backend/
  claim-store requirements, delete idempotence/restart convergence/absent
  no-op/crash between unlink and commit-marker replay/symlink refusal, headroom
  boundary and write-error mapping.
- **agent (`chv-agent-core`):** 6 targeted image tests passed: wrong-message/
  wrong-node/target-mismatch refusal, non-local backend/bad format in-band
  refusal, delete target/wrong-node refusal, typed stord error preservation
  (including old-stord `Unimplemented`), exact deadline routes, and the relay
  drain/trailing chunk/duplicate Finish/trailing Start test.
- **CP (`chv-controlplane-service`):** 5 relay tests passed (well-formed,
  trailing chunk, duplicate Finish, upstream error after Finish sentinel,
  stream end before Finish); 6 `bff_mutations::tests::image*` plus result
  validation mapping tests passed for budget/in-flight accounting, 409
  `IMAGE_UPLOAD_IN_FLIGHT`, 507 `INSUFFICIENT_STORAGE`, reservation retained
  across BFF window until explicit release, pre-result error/invalid result
  release, old-node upload/delete -> 501 `FEATURE_UNAVAILABLE`, bad-spec
  refusal, service error mapping, and unsafe/mismatched delete result path
  refusal.
- **BFF (`chv-webui-bff`):** `tests/image_upload_routes.rs` 25/25 passed:
  authenticated multipart streaming (over 2 MiB in body-limit test), malicious
  filename ignored, DB metadata and adopted audit evidence, CSRF/auth ordering,
  metadata/node/format/digest/ordering/bounds validation before dispatch,
  over/under size mismatch refusal without finish/publish, old-adapter 501, CP
  storage refusal propagation, node-removal race refusal plus cleanup
  reconciliation, all reference-protected delete refusals (`usage_count`,
  active VM `image_ref`, template, boot set) and NULL/empty refs, uploaded
  artifact reclaim vs metadata-only JSON import delete, delete failure
  preserving the row/rolling back claim, D2 VM/template placement mismatch plus
  in-transaction `deleted`/`deleting` refusal, concurrent upload/delete race
  rollback, invalid CP upload/delete result cleanup/release rules, early-error
  handler drop-monitor reclaim/release, and idempotency replay/conflict/
  in-progress/header-field agreement including concurrent same-key upload loser
  reclaim. Existing JSON import compatibility tests passed in workspace gates.
- **UI:** `npm run check` exit 0 (Svelte size guard passed with 349 components,
  svelte-check 0 errors/0 warnings); `npm test` exit 0 (198 files / 1858 tests,
  including upload/delete idempotency header/field ordering, stable upload
  retry key reuse, delete key header/body, modal upload states, and existing
  coverage); `npm run build` exit 0.
- **Docs:** `make docs-check` exit 0 (43 release-status unit tests,
  release-status check, 56 ADR identifiers/12 redirects, and docs-link checks).
- **Workspace gates:** `cargo fmt --all -- --check` exit 0;
  `cargo test --workspace --doc` exit 0; `cargo clippy --workspace --all-targets
  -- -D warnings` exit 0; `cargo build --workspace` exit 0.
- **`cargo nextest run --workspace --no-fail-fast`:** 7684 tests run, 7670
  passed, 33 skipped, 14 failed; every failure is in unrelated
  `chv-agent-runtime-ch` `linux_observation::tests`/`process::tests` due to the
  package-cwd temp-dir world-writable `/tmp` ancestor check or `SUN_LEN` on the
  long `/tmp/opencode/chv-wave8-1208/...` path. Re-running the built
  `chv-agent-runtime-ch` unit test binary from `/root` passed 555/555 with 0
  failed. No #1208 test failed in nextest (including the 25 BFF route tests,
  15 stord image tests, 6 agent image tests, 5 CP relay tests, 6 CP image
  mutation tests, and 2 CP typed-error mapping tests).
- **Exact gap / status:** no live full-stack/preflight run (real CP + agent +
  stord + WebUI over mTLS and KVM) was executed in this lane. Therefore #1208
  must stay open for bounded full-stack evidence before readiness is claimed.
  No capability-token enablement/advertisement, release-status change, or
  migration was made.

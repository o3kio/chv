# Issue #1208 implementation plan: streamed image upload and reclaim

**Status:** bounded implementation plan for Wave 8 Lane L8 (approved D1–D8).
**Baseline:** rebased onto `origin/main@1aa037fc`, worktree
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
  the stream). The upload path registers an in-process active-operation marker
  and persists a code-initialized durable `image_upload_recovery` row before
  spawning the CP upload task (phase `uploading`, 60 s lease refreshed every
  20 s). Both recovery tables carry code-initialized durable lease ownership
  columns (`lease_owner`, `lease_generation`) minted on insert/acquisition; the
  handler heartbeat, metadata `committed` transition, cleanup/release
  transitions, error recording and recovery sweeps all name the exact
  owner/generation token, so a stale actor cannot mutate another actor's row.
  Its drop-safe task guard stays armed until the image metadata/audit commit
  atomically marks the row `committed` (and disarms the guard), or until
  validated CP delete cleanup confirms artifact absence. On early handler
  error/cancellation the drop monitor keeps the recovery lease heartbeat and
  in-process active marker alive until the spawned upload task is definitively
  terminal (bounded wait, then cancel and await completion), and recovery
  sweeps never adopt active in-process uploads or confirm artifact absence
  while a live upload task could still publish. The durable phase is
  authoritative after task termination: `uploading`/`cleanup_pending` reclaim
  through the upload operation id, mark `cleanup_confirmed`, release the
  reservation, and mark `released`; `committed`/`cleanup_confirmed` release
  only and never delete a committed image artifact. Unconfirmed cleanup stays
  `cleanup_pending`, and failed release is recorded durably
  (`committed`/`cleanup_confirmed` + error) rather than logged only. Startup
  recovery processes all non-released upload rows synchronously before the
  HTTP listener begins serving; the 30 s periodic worker retries expired
  leases. Terminal `released` upload rows older than 7 days are pruned in
  bounded batches (128 per sweep), preserving active rows. BFF code initializes
  both recovery tables (`image_delete_recovery`, `image_upload_recovery`) and
  their indexes; no CP migration is added.
- The CP in-flight budget reservation stays counted across the BFF metadata
  commit window after a successful upload result and is released through the
  default trait method `release_image_upload` only after the BFF commits its
  metadata/audit transaction, or after validated cleanup confirms the artifact
  is absent (`deleted || !existed`). Pre-result errors and invalid CP results
  release immediately. CP accounting holds a shared `image_budget_gate` across
  the committed-sum read and in-flight insertion, and explicit release also
  takes the gate, so concurrent commit/release interleavings cannot overcommit
  or leak reservations. Both BFF and CP validate result identity, format, exact
  size, canonical lowercase `sha256:<64 hex>`, expected digest, and a safe
  absolute runtime path ending `<image_id>.qcow2` (delete results validate
  identity/path too).
- stord import claims are validated before claiming and aborted on every
  pre-publish failure, cancellation, or dropped future; a publish disarm keeps
  pending evidence only for the genuine post-publish crash window. Pending
  import/delete claims bounded older than 24 h are pruned alongside committed
  retention so abandoned rows cannot poison ids forever; pending delete claims
  carrying a removal intent are excluded from stale pruning.
- Delete snapshots and claims the image in a short SQLite write transaction
  (`status='deleting'`, optional durable `Running` idempotency row, durable
  `image_delete_recovery` row in phase `claimed` with a 60 s lease and
  owner/generation token), then crosses a durable `dispatched` phase transition
  (fenced by the same owner/generation) before the CP delete call. Only before
  dispatch, or on definitively pre-side-effect failures (`BadRequest`, CP 400,
  or 501 `FEATURE_UNAVAILABLE`), does the handler roll back the previous
  status, the Running claim, and the recovery row; rollback re-reads the row
  inside the same `BEGIN IMMEDIATE` transaction and requires the expected phase
  plus exact lease owner/generation before restoring anything. Every handler
  and recovery phase transition, rollback, completion and retry-error update
  is fenced by owner/generation, and recovery skips in-process active delete
  operations. After dispatch, every failure (ambiguous timeout/loss, 5xx/503,
  invalid result) or post-CP validation conflict retains `deleting` + durable
  recovery state and re-drives the idempotent CP/stord delete with the original
  operation id. Successful finalize atomically commits soft-delete, operation
  `Succeeded`, recovery `completed`, and audit; recovery finalize enqueues a
  system-attributed audit-outbox row (`actor_role='system'`, actor
  `system:image-delete-recovery`, original `operation_id` and `requested_by` in
  the row/metadata, same action/method/path/resource/outcome as online delete)
  in that same transaction rather than dropping audit evidence. Post-CP
  reference/row race validation failures mark `needs_attention` + operation
  Failed `IMAGE_DELETE_NEEDS_ATTENTION` while leaving the image `deleting`
  (never restoring `available` when the artifact may be gone). Startup
  recovery processes every non-terminal delete row synchronously before the
  HTTP listener begins serving; the 30 s periodic sweep and replay-time handler
  call recover expired leases (`claimed` safely rolls back; `dispatched`
  re-drives idempotent CP/stord delete; `finalize_pending` finalizes).
  Terminal `completed` delete rows older than 7 days are pruned in bounded
  batches (128 per sweep), preserving `needs_attention` and active rows.
  VM/template creation and boot preparation re-read image status
  inside their own write transactions and refuse `deleted`/`deleting` rows;
  boot preparation refuses `deleting` at initial lookup and revalidates status
  inside both finalize paths before inserting boot sets or updating capability.
  stord delete durably records an `artifact_intent` marker with the target path
  and observed `existed` before unlinking, then records `artifact_removed` and
  commits; crash/restart replay verifies the path/unlink and retains the
  original `existed` outcome (refusing to delete a newly recreated artifact when
  `existed=false`).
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
  race keeping `deleting`/needs-attention; delete invalid CP result path/
  identity retaining durable claim and converging on idempotent replay;
  ambiguous CP failure preserving the claim and re-driving the original
  operation id (keyed and unkeyed); delete crash/restart recovery for
  `claimed`/`dispatched`/`finalize_pending` plus expired-lease replay recovery;
  upload post-CP-success cancellation cleanup+release, durable failed-release
  retry, and lease-expiry reconciliation; stord delete intent crash/replay and
  recreated-artifact refusal; boot-prep delete-race rejection (existing and new
  boot-set finalize paths); delete artifact reclaim/refusal; audit rows
  success/failure/role denial.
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
`feat/1208-streamed-image-upload` (rebased onto `origin/main@1aa037fc`;
original implementation/review-hardening commit `aa38a3d9` plus a signed
review-fix commit `Refs #1208`, not pushed). #1208 stays open.

- **Proto:** additive edits only at file tails; workspace build regenerated
  Rust. `buf 1.76.0` `lint` exit 0 and
  `breaking proto --against '.git#branch=main,subdir=proto'` exit 0 (unchanged
  in the review-fix round).
- **stord (`chv-stord-core`):** `cargo test -p chv-stord-core --lib
  image::tests` 17/17 passed, including the new durable pre-unlink intent
  failpoint test (`delete_crash_after_unlink_before_removed_marker_replays_with_recorded_existence`)
  and `delete_intent_replay_preserves_existed_false_and_refuses_recreated_artifact`.
  Coverage includes valid upload/mode/digest/replay/conflicts, unsafe
  ids/traversal/parameters, message/chunk/trailing-message violations,
  magic/size/SHA-256 mismatch, pre-publish claim abort and retry,
  dropped-future claim abort, stale pending import/delete expiry (pending
  intent claims excluded), ambiguous post-publish adoption rules, local-
  backend/claim-store requirements, delete idempotence/restart convergence/
  absent no-op/crash between unlink and commit-marker replay/symlink refusal,
  headroom boundary and write-error mapping.
- **agent (`chv-agent-core`):** unchanged in the review-fix round; prior 6
  targeted image tests passed (wrong-message/wrong-node/target-mismatch
  refusal, non-local backend/bad format in-band refusal, delete target/wrong-
  node refusal, typed stord error preservation including old-stord
  `Unimplemented`, exact deadline routes, relay drain/trailing chunk/duplicate
  Finish/trailing Start).
- **CP (`chv-controlplane-service`):** `cargo test -p
  chv-controlplane-service --lib image_` 18/18 passed, including the new
  `image_budget_serializes_reservation_with_metadata_commit_and_release`
  interleaving test proving committed-sum read + reservation insertion are
  serialized with explicit release. Prior relay tests passed (well-formed,
  trailing chunk, duplicate Finish, upstream error after Finish sentinel,
  stream end before Finish); `bff_mutations` image tests cover budget/
  in-flight accounting, 409 `IMAGE_UPLOAD_IN_FLIGHT`, 507
  `INSUFFICIENT_STORAGE`, reservation retained across the BFF window until
  explicit release, pre-result error/invalid result release, old-node upload/
  delete -> 501 `FEATURE_UNAVAILABLE`, bad-spec refusal, service error
  mapping, and unsafe/mismatched delete result path refusal.
- **BFF (`chv-webui-bff`):** `cargo test -p chv-webui-bff --test
  image_upload_routes --test image_prepare_boot` passed 37/37 route tests and
  8/8 prepare-boot tests; `cargo test -p chv-webui-bff --lib
  image_recovery_fencing_tests` passed 3/3 unit tests. New review-fix coverage:
  - `delete_invalid_cp_result_retains_deleting_claim_and_converges_by_replay`
    covers mismatched identity/path and CP-removed-file-with-invalid-result;
    asserts the row stays `deleting`, recovery stays `dispatched`, no delete
    audit is committed, and idempotent replay with the original operation id
    converges to `deleted`/`Succeeded`/`completed` without ever exposing
    `available` with a missing artifact.
  - `delete_revalidates_row_and_references_after_cp_call_and_keeps_durable_state`
    covers post-CP VM-reference and row-rename conflicts: `deleting` is
    retained, operation becomes Failed `IMAGE_DELETE_NEEDS_ATTENTION`, recovery
    becomes `needs_attention`, and neither stale nor startup recovery
    resurrects the row.
  - `delete_ambiguous_cp_failure_retains_claim_and_redrives_same_operation_id`
    covers 503/502 ambiguous failures for keyed replay and unkeyed recovery,
    re-driving the idempotent CP delete with the original operation id.
  - `delete_crash_recovery_startup_handles_claimed_dispatched_and_finalize_pending`
    and `delete_replay_recovers_expired_claim_before_reporting_in_progress`
    prove crash/restart recovery across all durable phases and replay-time
    lease-expiry recovery.
  - `delete_failure_rolls_back_claim_and_allows_same_key_retry` preserves
    safe rollback only for definitively pre-side-effect 501 refusal.
  - `upload_cancellation_after_cp_success_cleans_artifact_and_releases_reservation`
    aborts the HTTP future after CP Finish and before metadata commit, proving
    the guard reclaims via the upload operation id and releases the
    reservation with recovery phase `released`.
  - `upload_release_failure_is_durable_and_retried_by_recovery` proves failed
    release is recorded on the durable row (`committed` + error) and retried
    by recovery to `released`.
  - `upload_recovery_lease_expiry_reconciles_crashed_upload_operation_state`
    proves fresh leases are skipped and expired `uploading`/`committed` rows
    are reconciled with original operation ids.
  - `startup_recovery_skips_live_upload_request_until_terminal` and
    `startup_recovery_skips_live_delete_request_and_preserves_owner` invoke
    startup/periodic recovery while an in-process HTTP request is live and
    prove active rows are skipped with owner/generation preserved and no
    duplicate side effects.
  - `upload_cancellation_lease_expiry_race_cannot_cleanup_before_task_terminates`
    cancels the handler while the upload task is gated, expires the durable
    lease, and proves recovery cannot confirm absence or release while the
    task can still publish; after the task resolves the monitor reclaims and
    releases exactly once with no orphan artifact/row/reservation.
  - `cancelled_handler_after_metadata_commit_releases_without_deleting_artifact`
    proves the post-cancellation monitor treats durable `committed` as
    authoritative and releases without deleting the committed artifact.
  - `upload_recovery_by_id_respects_existing_lease_and_fences_generation`
    proves by-id recovery does not steal a live lease and advances the fencing
    generation when acquiring an expired lease.
  - `image_recovery_prunes_bounded_terminal_rows_and_preserves_active_or_attention`
    proves 7-day terminal pruning is bounded to 128 rows per sweep for delete
    `completed` and upload `released` rows while preserving `needs_attention`,
    active leased, committed, and recent terminal rows.
  - `delete_crash_recovery_startup_handles_claimed_dispatched_and_finalize_pending`
    additionally asserts recovered `finalize_pending` commits exactly one
    system-attributed audit/outbox row with the original `operation_id`,
    `requested_by` metadata, action/method/path/resource/outcome/status.
  - Unit tests in `image_recovery_fencing_tests` prove stale upload
    owners/generations cannot transition/release/record errors, stale delete
    owners/generations cannot roll back/finalize/record attention/errors, and
    the rollback-vs-dispatch race re-reads phase plus owner/generation inside
    the `BEGIN IMMEDIATE` transaction so a stale or phase-mismatched rollback
    is a safe no-op.
  - `prepare_boot_rejects_image_claimed_deleting_or_deleted` plus finalize
    helper race tests cover rejecting `deleting`/`deleted` at initial lookup
    and inside both existing-boot-set and new-boot-set finalize transactions.
  - `cargo test -p chv-controlplane
    image_startup_recovery_precedes` (bootstrap unit test) pins that both
    image startup recovery calls precede HTTP listener bind/serve and the
    periodic sweep worker starts after listener setup and owns only
    `recover_stale_image_*`.
  Existing route coverage remains: authenticated multipart streaming (over
  2 MiB body), malicious filename ignored, DB metadata/audit evidence,
  CSRF/auth ordering, metadata/node/format/digest/ordering/bounds validation
  before dispatch, over/under size mismatch refusal without finish/publish,
  old-adapter 501, CP storage refusal propagation, node-removal race refusal
  plus cleanup, all reference-protected delete refusals including NULL/empty
  refs, uploaded artifact reclaim vs metadata-only JSON import delete, D2 VM/
  template placement mismatch plus in-transaction `deleted`/`deleting`
  refusal, concurrent upload/delete race rollback, invalid CP upload result
  cleanup/release rules, early-error handler drop-monitor reclaim/release, and
  idempotency replay/conflict/in-progress/header-field agreement including
  concurrent same-key upload loser reclaim.
- **UI:** Restored the import modal's accessible name to `Import image` after
  #1208 renamed it to `Add image`, keeping the palette command (`/images?import=1`
  via `RouteIntentHandler`), `/images` action, and dialog naming aligned while
  retaining the default streamed qcow2 upload tab and the truthfully labelled
  advanced/admin metadata-only registration tab. Verified with Node 22.17:
  `npm run check` exit 0 (349 components, svelte-check 0 errors/0 warnings);
  `npx vitest run src/lib/components/storage/ImportImageModal.test.ts
  src/lib/shell/route-intent.test.ts src/lib/stores/search.test.ts` passed
  3 files / 23 tests; `npx playwright test
  tests/e2e/unified-search-commands.spec.ts --reporter=line` passed 10/10,
  including `create and import commands open real forms without submitting
  mutations`.
- **Docs:** `make docs-check` exit 0 (43 release-status unit tests,
  release-status check, 57 canonical ADR identifiers/12 redirects, and docs
  link checks).
- **Workspace gates (this review-fix round):** `cargo fmt --all -- --check`
  exit 0; `cargo test --workspace --doc` exit 0; `cargo clippy --workspace
  --all-targets -- -D warnings` exit 0; `cargo build --workspace` exit 0. The
  targeted `image_recovery_fencing_tests` 3/3, route tests 37/37,
  prepare-boot 8/8, and bootstrap startup-order test 1/1 all passed. A full
  `cargo nextest run --workspace --no-fail-fast` gate from a trusted short-path
  copy (`/root/git/chv-wave8-gate`, identical tree) passed 7723 tests with 33
  skipped and 0 failed (139.4 s); that gate covered the Rust changes before the
  UI-only dialog-name amend, which changes no Rust source.
- **Exact gap / residual limits:** no live full-stack/preflight run (real CP +
  agent + stord + WebUI over mTLS and KVM) was executed in this lane, so #1208
  remains open for bounded full-stack evidence before readiness is claimed.
  Additional residual limits disclosed for this review-fix round: recovery
  tables and their owner/generation/retention columns/indexes are BFF
  code-initialized with `ensure_sqlite_column` upgrades (no CP migration);
  delete recovery is bounded by leases, owner/generation fencing, and
  idempotent re-drive of the original operation id, and rows marked
  `needs_attention` after post-CP metadata/reference conflicts require
  operator follow-up rather than automatic resurrection; upload recovery
  retries cleanup/release every 30 s and keeps reservations counted on
  unconfirmed cleanup/failed release (fail-closed, never silently leaks);
  upload cancellation/drop monitoring keeps the heartbeat alive until the
  spawned task is terminal (bounded 60 s wait then abort+await) and the
  committed phase wins over optimistic cleanup; recovered delete finalize
  writes system-attributed audit evidence in the mutation transaction;
  terminal delete `completed`/upload `released` rows are retained 7 days and
  pruned in bounded batches; startup recovery runs synchronously before HTTP
  serving, so startup latency includes any outstanding idempotent recovery
  re-drive; stord intent claims are not stale-pruned and a recreated artifact
  observed after `existed=false` is refused with
  `IMAGE_DELETE_REPLAY_CONFLICT` to avoid deleting new data. No
  capability-token enablement/advertisement, release-status change, or
  migration was made.

## 9. Dated implementation/evidence outcome addendum (2026-12-29)

**Date:** 2026-12-29
**Status/verdict:** **PARTIAL bounded live evidence; #1208 remains open and is
not qualified.** Canonical attempt 3 recorded 176 live assertions: **173 PASS
/ 3 FAIL** (`qualification_rc=1`). Two assertions and the final nonterminal
upload-recovery audit failed on one live product defect; all other executed
scenarios passed. Full scenario matrix, commands, environment, exact hashes,
attempt history, and non-claims are in
[streamed-image-upload-1208.md](../evidence/streamed-image-upload-1208.md).

**Baseline and build:** candidate
`a34553a4c4da2dcd886d674e7da45810b102dd21` (tree
`ede001aab2c18ea68be3f436f5f218198148f55e`, branch
`evidence/1208-image-upload-qual`), production-default release binaries built
with `rustc 1.98.1` / `cargo 1.98.1`. Standard
`cargo build --release --workspace --locked` failed (`rc=101`) on the
pre-existing `tungstenite 0.30.0` lockfile dependency reference to
`thiserror 2.0.21` versus resolved `thiserror 2.0.27`; a temporary one-line
normalization was used only for the offline `--locked` build (`rc=0`) and
`Cargo.lock` was restored byte-exact
(`a65895170707960e3706bcf41ac9e30e331634002694f026c108524f784c5bd4`). Per
plan §4/§16 this is a disclosed pre-L0 gap, not a standard qualification
build. Build provenance:
`/tmp/opencode/qual-1208-wave9-build/build-provenance.txt` sha256
`002b4ca1f97117da22d18272be0c5d16deefd8ba994fc0902ccec23a31177baa`.

**Executed live environment/command:** host Ubuntu 24.04.5 LTS, kernel
`6.8.0-155-generic`, 32 CPUs, Cloud Hypervisor v53.0, host lab VMs/services
left active and undisturbed; isolated `unshare` mount/net/pid deployment under
`/tmp/opencode/qual-1208-wave9-*`. Command:
`timeout 1100 bash /tmp/opencode/qual-1208-wave9-run.sh` (attempt 3 window
`2026-12-29T12:18:11Z`–`12:23:16Z`, `deploy_rc=1`), archive
`/tmp/opencode/qual-1208-wave9-artifacts/full-20261229T121833Z`
(`result-summary.txt` sha256
`73934b0b5497c970f4c0cbd477585f59d9ad76ba721dc7956820e982942322a2`,
`qualification.log` sha256
`fb2a72c0a43f2582c36abb5f445facf4921ef5757c1e529770297a60ef55568c`).
Attempt 1 (`total=124 passed=108 failed=16`) and attempt 2 (`total=176
passed=163 failed=13`) are preserved with their harness-only failures
diagnosed; attempt 3 fixed the harness JSON `Content-Type`/ordering issues and
is canonical.

**Passed live coverage:** candidate/binary provenance baseline, auth/CSRF,
pre-dispatch validation, node headroom, global budget and in-flight
reservations, successful streamed qcow2 upload (artifact path/size/mode/SHA-256,
metadata, `qemu-img info`/`check`, idempotent replay/conflict), failure
cleanup (oversize/short/magic/checksum), 60 s idle timeout and client
disconnect cleanup, CP SIGKILL crash-window recovery (with disclosed
SQLite-seeded committed/dispatched boundary states), extra-node enrollment
(node4 `TenantReady`/fresh health/inventory), old-node 501 and non-local
`lvm` 422 upload refusals, D2 placement mismatch/refusal, reference-protected
delete, unreferenced delete/reclaim/replay/key-conflict, deleted-image
template/VM refusal, JSON metadata-only import and `chvctl` import/list/delete,
synthetic deleting/deleted/VM-reference races, and final artifact/DB/budget
audits except recovery convergence.

**Live product defect (unresolved gap):** an upload refused with typed
pre-side-effect error by an old agent (`501 FEATURE_UNAVAILABLE`, node2) or a
non-local `lvm` backend (`422 IMAGE_LOCAL_BACKEND_REQUIRED`, node3) creates no
artifact/temp, but its durable `image_upload_recovery` row
(`42b6263c6243bf84546f94d3c9ae4d0e` and
`555cfc6d99e5b470a9eddd03955e51de`) remains `cleanup_pending` with
`last_error` containing the failed `delete_image` 501/422 refusal
(`lease_generation=2` in the convergence snapshot; the final persisted DB
records `lease_generation=4` after later startup-recovery attempts). It did
not converge across 30 s periodic sweeps (`12:22:20Z`, `12:22:50Z`) or
subsequent CP restarts (startup recovery at `12:23:08Z`), so final audit
reported two nonterminal rows. No hidden temp or
committed artifact leaked and committed uploaded bytes were `8,912,904` of
`1,073,741,824`, but truthful terminal status/reservation convergence is not
met. This must be fixed in a separate disclosed lane with regression tests and
live requalification; this evidence branch did not patch source/binaries or
manually release rows.

**Disclosed gaps/non-claims:** not full readiness/release/capability
qualification and not closing #1208; pre-L0 lockfile-normalized build gap; no
exclusive `/dev/kvm` lab, so matching-node1 template clone/VM create success
and live image boot were skipped (`qemu-img info`/`check` proves readable
qcow2 structure, not CH boot); `chv-stord` process restart was not exercised
live (combined BFF/CP restart and durable stord claims were inspected);
non-local delete path was not exercised end-to-end because CP 422 refusal
would retain durable `deleting`/`dispatched` retry state; crash/race boundary
rows were SQLite-seeded while isolated CP was stopped/SIGKILLed (seeded
crash-window rows recovered and remained terminal in the final DB; separate
`qual-syn-*` race rows were removed); per-request 100 GiB cap was checked at
metadata boundary only; no UI/browser qualification.

**High-risk disclosure:** this evidence verifies the streaming upload data
path, quota/budget/reservation accounting, and delete/reclaim data-loss path.
The candidate evidence commit is documentation-only: no production code,
proto/generated Rust, migration, lockfile, `CHANGELOG.md`, capability token,
release status, or binary was changed. Linked verification evidence is
[streamed-image-upload-1208.md](../evidence/streamed-image-upload-1208.md) and
the preserved `/tmp/opencode/qual-1208-wave9-*` archives; the live defect
above remains an explicit unresolved gap.

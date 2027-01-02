# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- **Online add-host and compute-node enrollment (#1350).** Post-`rc.23` work
  adds an admin-only WebUI **Add host** flow on `/nodes` (node-bound invitation
  + one-time strict JSON `chv-join-<node-id>.chvjoin` bundle over the existing
  mTLS/BFF edge) and a CLI fresh-node path (`chvctl node join-token
  create|list|revoke` plus a prompt-only checked one-liner). The shipped
  `chv-node-join` helper consumes bundles or join tokens, verifies CP TLS and
  artifact checksums before host changes, generates node keypairs locally,
  enrolls via a bootstrap-class `EnrollNode` path or token-only CSR `JoinNode`
  with public `GetEnrollmentTrust`, and stages a managed identity generation
  without interrupting the cluster or rewriting existing config/services. New
  BFF routes are admin/viewer role-gated, CSRF-protected, audited, rate-limited
  (30 admin mutations/min/actor; 60 enrollment attempts/min/source IP), return
  `no-store` on every response, and never log/persist bundle or token secrets.
  Invitations, bootstrap serials, and join tokens are SHA-256-only at rest,
  bounded TTL/uses, revocable, and synchronously retired on cancel/expiry;
  replay is refused fail-closed. Certificates carry explicit
  `chv-cert-class=managed`/`bootstrap` OU markers with a `CHV_STRICT_NODE_CERT_CLASS`
  legacy gate; joined nodes set `console_enabled = false`, do not write
  `jwt.secret`, and report the console explicitly unavailable until per-node
  console trust (ADR-029 §6.1). Packaging includes `chv-node-join` in tarballs,
  `.deb`/`.rpm`, release workflow, quick-install, and smoke tests. Multi-host
  remains **CODE-SUPPORTED, UNQUALIFIED**; no availability or field-qualification
  claim is added. Contracts: cluster API §3.4, WebUI BFF spec, ADR-029/030 and
  multi-host-PKI runbook.
- **Managed serial-console and boot-log relay through the BFF (#1348, #1345).**
  Post-cut work on `main` after rc.23 (not in `v0.4.0-rc.23`): the browser
  uses the same-origin `/ws/vms/{node_id}/{vm_id}/console` WebSocket route on
  the BFF's existing HTTP(S) listener and boot-log reads use
  `POST /v1/vms/console`. The BFF bridges both to the owning agent over the
  **existing** control-plane → agent mTLS gRPC transport (`[agent.grpc]`,
  default `:9443`) on multi-host or the existing Unix socket on single-host
  through the agent `ConsoleService`; there is **no new node port** and no
  direct `:8444` exposure. Direct binary `[http_tls]` support is **basic
  WebUI/API only**; browser and `chvctl` serial-console and boot-log access
  require the installed proxy-only nginx TLS edge, and the edge alone does not
  enable or qualify the managed relay. `console_bind = "127.0.0.1:8444"`
  remains loopback-only and **must never be exposed**; nginx forwards
  `/ws/vms/...` unchanged to the BFF and no longer requires per-node `:8444`
  map entries. Console/boot-log tickets
  use a **CP-only Ed25519 signing keypair** with signed node-bound claims
  (`node_id`, `aud`, `jti`); agents hold only the public verification key.
  **Prerequisites/limitations:** default installers/packages do **not**
  generate or configure console signing keys. Operators must manually
  provision `[secrets] console_ticket_signing_key_path` on the control plane
  and `[secrets] console_ticket_verify_key_path` on every agent (see
  `docs/OPERATIONS.md`); until then console/boot-log fail closed with typed
  `503 CONSOLE_ROUTE_UNAVAILABLE`, old/missing-capability agents fail closed
  the same way, and there is no silent `:8444` fallback. Legacy direct mode
  (`agent_ws_address`, `?proxied=false`, legacy nginx map) requires explicit
  default-off top-level `console_legacy_direct_enabled = true` opt-in (not
  under `[secrets]`). The managed
  multi-host console/boot-log relay remains **`[CODE-SUPPORTED, UNQUALIFIED]`**:
  live single-host UDS and multi-host mTLS bridge evidence, cross-node ticket
  rejection/replay, revocation/rotation, old-agent refusal, VM stop/delete
  drain, reconnect/backpressure, and no-`:8444` firewall evidence remain
  unqualified; see ADR-029 and `docs/DEPLOYMENT.md`.
- **ADR-022 dual VM boot model (`firmware` + `direct_kernel`).** Post-cut
  work on `main` after rc.23 (not in `v0.4.0-rc.23`): the runtime payload and
  agent lifecycle support a kernel plus optional initramfs and validated
  command line selected from a content-addressed managed boot-artifact set,
  with durable v1 boot identity persisted in a per-VM sidecar and re-verified
  on respawn/restore. The BFF adds `boot_mode`/`cmdline` selection and
  operator-gated `POST /v1/images/prepare-boot` (bounded read-only extraction
  into a node-local managed store; no host-path override), CLI boot selection
  (`--boot-mode`/`--cmdline`; no WebUI boot selector), and
  control-plane/migration fail-closed identity handling (including
  image-scoped direct-kernel architecture resolution), cross-mode validation,
  transactional config/sidecar updates, migration-adoption boot-identity
  reconciliation, and destination architecture admission. Firmware
  remains the default; direct-kernel remains Linux-only, local
  content/digest identity only (no signatures/Secure Boot), with no multi-node
  artifact distribution. Direct-kernel is **CODE-SUPPORTED, UNQUALIFIED**:
  snapshot/migration and full-stack live qualification remain open, and
  `#1253` stays open for the remaining qualification gaps. Evidence:
  [`docs/evidence/adr-022-direct-kernel-1253.md`](docs/evidence/adr-022-direct-kernel-1253.md).
- **WebUI Day-2 ergonomics and maintenance actions (post-rc.23, not in `v0.4.0-rc.23`).**
  The SvelteKit WebUI now restores the `/templates` route (keeping `/storage`
  as the `/volumes` compatibility redirect), adds bounded bulk delete,
  pause-first migrate with an explicit target node, and snapshot with one
  shared explicit name using existing BFF endpoints, adds serial-console
  clipboard paste and fullscreen toggle (VGA and Ctrl-Alt-Del remain
  unimplemented), and adds truthful maintenance-window create/cancel
  coordination records plus host action controls on the maintenance page.
  Maintenance windows do not automatically enter maintenance, drain, pause
  scheduling, stop or migrate VMs, or evacuate hosts; BFF/Core remain the
  authority for lifecycle actions, and no HA, auto-failover, live-migration,
  or qualification claim is made.
- **Enterprise WebUI visual system and compact resource workspaces (#1175, #1176–#1186).**
  The SvelteKit UI now uses bundled IBM Plex Sans/Mono fonts, shared compact
  button/input/status/help/control primitives, a resizable/collapsible shell
  with docked task controls, compact full-width inventories with optional
  inspectors, compact resource details, Overview triage, task diagnostics,
  provisioning/confirmation dialogs, and Architecture Designer surfaces.
  Automated qualification covers 12 mocked-BFF journeys, 42 verified
  screenshots, Axe non-contrast/reflow checks, and 4/4 density measurements
  (Instances table header 173.38 px with 20 complete rows at 1440×900; 17 rows
  at 1280×800). Existing lifecycle/authorization/mutation/redaction semantics
  and backend contracts are unchanged. Manual keyboard/screen-reader and human
  operator qualification remain pending under #1187, #1123, and #1133; #1175
  and #1187 are not closed by automated evidence.
- **Core-managed volume snapshot/clone copy authority — row 10 slice.**
  Post-cut work on `main` after rc.23 (not in `v0.4.0-rc.22` or
  `v0.4.0-rc.23`): core-managed `SnapshotVolume`/`CloneVolume` now resolve
  authority fail-closed from the durable volume-owning node at accept
  (missing/NULL/`core-native`/unknown refused before journaling), carry a
  durable `volume-copy-authority=core-managed;` idempotency-key marker while
  preserving raw dispatch payloads, and dispatch/replay/observe through Core
  instead of the legacy copy replay lane. The control plane validates copy
  authority before send: marked Core rows use direct Core snapshot/clone RPCs
  with no legacy replay metadata and join the Core ack/observation family,
  reusing the #959 capacity-scaled deadline policy but never entering the
  legacy lane or emitting legacy lane metrics. Core-marked, malformed, and
  authority-mismatched rows are refused pre-send from the legacy lane and
  send seams; mixed-version/stale capability rows cannot route Core copies
  into legacy replay, and the agent advertises `legacy_copy_replay_v1` only
  for exact `legacy` authority while routing Core copy handlers before the
  legacy replay fence. Explicit `legacy` compatibility is preserved
  (unmarked keys, supervised lane, replay fence/marker, and deterministic
  `[orchestrator.legacy_copy]` parsing/defaults; lane budgets remain
  legacy-only). Proto field/schema compatibility and migration hashes are
  unchanged. Row 10, #1050, and the ADR-050 verdict remain OPEN/NO-GO; no
  legacy-removal claim is made.
- **Node-control operation truth (P5-L1, #1050 adjacent finding).** Post-cut
  work on `main` after rc.23 (not in `v0.4.0-rc.22` or `v0.4.0-rc.23`):
  `PauseNodeScheduling`, `ResumeNodeScheduling`, `DrainNode`,
  `EnterMaintenance`, and `ExitMaintenance` now terminalize their CP-only
  operation rows synchronously with truthful audit/outbox semantics rather than
  being accepted without a dispatch target and later failing
  `DISPATCH_FAILED`. Retry/reconciliation covers fresh-id BFF/WebUI retries,
  legacy `Pending`/`Accepted`/`Failed` rows, generation monotonicity and
  tombstones, membership/drain failure paths, and strict-terminal preservation;
  node-control handler serialization assumes a single-writer control-plane
  deployment. No multi-host evacuation or `PauseNodeScheduling` capability
  claim is made; #1050 remains OPEN/NO-GO.
- **VM `desired_generation` read exposure and snapshot-restore fence.**
  Post-cut work on `main` after rc.23 (not in `v0.4.0-rc.22` or
  `v0.4.0-rc.23`): `/v1/vms` and `/v1/vms/get` now expose read-only
  `vm_desired_state.desired_generation` (as `0` when no desired-state row
  exists) on the additive BFF/proto/CLI JSON contract, and the VM detail/UI
  snapshot-restore flow displays it and sends it as `expected_generation`,
  failing closed before any API call when the generation is missing, zero, or
  invalid and surfacing stale `409 CONFLICT` outcomes truthfully. Row 4 remains
  narrow stopped-VM artifact qualification only; running/attached restore,
  snapshot integrity, memory, device/firmware compatibility, and broader
  restore cases remain unsupported/unqualified.
- **Core-managed running-VM snapshot hardening (E04, #866).** Post-cut work
  on `main` after rc.23 (not in `v0.4.0-rc.22` or `v0.4.0-rc.23`): the
  Core-managed `SnapshotVm` path now validates journal kind/VM subject before
  effects, rejects traversal, symlink components, and pre-planted destination
  entries at admission/check time (the residual same-host check-to-open TOCTOU
  is not closed atomically and is documented in the E04 evidence), serializes the
  per-VM `vm.info` → pause → snapshot → resume lifecycle under the adapter
  lock, maps post-send pause/snapshot/resume transport loss to
  `Ambiguous`/inspection instead of a definite failure, re-checks the durable
  lease-fence gate immediately before internal resume and leaves the guest
  paused on refusal, and keeps interrupted snapshot operations in
  `InspectRequired` recovery. Crash-paused guests still require operator
  inspection and explicit `ResumeVm` (no durable paused marker/auto-resume
  effector); the nested-KVM running-VM lane, restart mid-copy, cross-node and
  5-node lanes remain unrun, #866 remains open, and no qualification or E11
  claim is made.
- **Row 8/9 legacy-authority disposition audit.** Post-cut test/documentation
  audit on `main` after rc.23 (not in `v0.4.0-rc.22` or `v0.4.0-rc.23`): adds
  an executable disposition table for the 42 legacy `AgentServer`/Core-executor
  surfaces audited for Row 8/9 disposition, including Core-routed compatibility
  handlers owned by other rows and explicit gate/contract surfaces
  (16 fail-closed legacy-only RPCs, 20 Core-routed compatibility RPCs,
  2 Core executor-only network commands, and 4 explicit carve-out/gate/
  observation/control-plane-only contracts), proto RPC inventory coverage with
  an explicit 10-RPC out-of-scope allowlist, and evidence-test existence
  checks. Tests cover all 16 core-managed fail-closed refusals, legacy
  reachability, request-entry non-gating for all 20 Core-routed handlers
  (qualified Core submission remains covered by the per-slice tests),
  `AttachNetwork`/`DetachNetwork` executor `Unsupported` with a seeded VM
  unchanged and empty adapter/controller call logs, shared carve-out/gate
  contracts, and control-plane-only `remove_node`. This is behavior-neutral
  test/documentation evidence only: no runtime behavior, migration, proto,
  qualification, or legacy-removal claim changes; rows 8/9 and #1050 remain
  open/NO-GO.
- **Core-managed VM pause/resume — row 9 slice.** This post-cut work is on
  `main` after the rc.23 cut and is **not in `v0.4.0-rc.22` or
  `v0.4.0-rc.23`**. Exact `core-managed` `pause_vm`/`resume_vm` legacy
  lifecycle RPCs now submit VM-subject Core operations (`PauseVm`/`ResumeVm`)
  through additive migration `0014_pause_resume_operations.sql`, extend
  `RequestedPowerState` with `Paused`, project desired `Paused`/`Running` into
  NodeCache, accept desired `Paused` on legacy-cache import and create, and
  treat a desired `Paused` VM as live for volume snapshot/clone copy gates.
  The agent ack waits for the executor's terminal outcome through re-dispatch
  replay; `resume_vm` keeps the current-epoch lease-fence authority check,
  persists an operation-scoped non-clearing resume authorization under the
  derived Core operation id before submission, and never lifts the fence,
  while the executor consults the durable fence, admits only the matching
  resume authorization, and clears just that authorization after adapter
  resume success. Start/reboot fence authorizations now also record the
  derived Core operation id so the executor sees the same id the handler
  minted. CP execution-ack handling includes both kinds while ambiguous
  dispatch errors keep bounded lifecycle retry semantics (no
  Core-observation/durable CP marker or
  `CoreOperationKind`/`GetOperationStatus` mapping). Exact `legacy` behavior is
  unchanged, the other row 9 effectors still fail closed in core-managed, and
  this slice claims no KVM/lab/release qualification or legacy-authority
  removal.
- **E07 portable NFS export registry/resolver (#1099).** `main` now has the
  admin-owned canonical `(server, export_path)` registry and optional
  `volumes.export_ref` placement/cleanup resolution, with audit-coupled
  registry mutations. This post-cut work is **not in `v0.4.0-rc.22` or
  `v0.4.0-rc.23`**. `export_ref` proves canonical identity linkage only, not
  dataset/fsid lineage; the cross-host/different-mount-path runtime lane
  remains unrun.
- **Core-managed standalone volume restore — row 3, local detached raw
  qualification.** This post-cut work is on `main` after the rc.23 cut and is
  **not in `v0.4.0-rc.22` or `v0.4.0-rc.23`**. `RestoreVolume`
  (`POST /v1/volumes/restore-snapshot` / legacy lifecycle `RestoreVolume` RPC)
  now has a Core-journaled path for **detached local raw `data` standalone
  volumes only**, with no NFS/export linkage, strict safe ASCII volume and
  owner IDs, a canonical safe snapshot name capped at 255 bytes, a positive
  caller-observed `expected_generation` fitting the signed journal column
  (`1..=i64::MAX`) and matching the volume's current desired generation, a
  pre-journal read-only snapshot-existence probe, and no attachments,
  live/ambiguous leases, or conflicting snapshot-family marker. Authority is
  explicit and fail-closed: exact `legacy` keeps the historic direct-stord
  restore and journals `expected_generation = NULL` (with no Core generation,
  detached, or verified-identity fence added to that legacy path), exact
  `core-managed` enters the Core path, and missing/NULL/`core-native`/unknown
  authority refuses before journaling or side effects; a Core-row replay after a
  downgrade to legacy is refused when it carries an explicit operation id or a
  positive caller-observed generation. **Downgrade caveat:** the refusal cannot
  identify an `E = 0` request with `desired_state_version = "auto"` as a Core
  row, so that replay retains the historical legacy path. **Non-local classes
  (`lvm`, `ceph`, `iscsi`, `nfs`), qcow2/unknown images, and attached volumes
  remain refused on core-managed nodes and legacy-only** — this is not
  all-class/all-case retirement and the
  legacy path preserves those behaviors unchanged. The BFF restore mutation
  trait and route accept optional `expected_generation` (absence/NULL/zero stay
  legacy-compatible, malformed or out-of-range values are `BadRequest`, and
  Core-managed CP accept requires a positive value fitting the signed journal
  column). The control plane resolves durable provenance, revalidates
  qualification before journaling and dispatch, preserves the
  `snapshot_op = "restore"` marker and operation-owner terminal clearing,
  reuses that marker fencing, and accepts/replays Core restores with durable
  `expected_generation` while preserving historical snapshot-name correlation
  and idempotency discriminator shapes. Succeeded replay returns the original
  operation without probes or intent writes; stale generations conflict; the
  orchestrator rechecks durable provenance/generation/attachment/lease/marker,
  performs a side-effect-free observation probe, dispatches additive provenance
  fields, joins the execution-acked/Core-observation/status families, and keeps
  Core restore rows out of the legacy copy replay lane even after a node
  downgrade; legacy rows retain their bounded/synchronous legacy copy behavior.
  Pre-send store-read failures while resolving authority stay in the bounded
  retry arm instead of entering observation, and unsafe journaled volume IDs
  are typed pre-send refusals.
  The agent adapter validates and translates the RPC into Core
  `MutationCommand::RestoreVolume` before journaling, the handler
  submits/waits for the terminal ack, `GetOperationStatus` maps
  `CORE_OPERATION_KIND_RESTORE_VOLUME = 9` to a volume subject, and projection
  records the observed volume generation without creating a VM-axis
  projection/session. Additive Core migration
  `0012_restore_volume_operation.sql` extends operation kind/subject
  constraints with no standalone Core volume table. The Core runtime
  re-validates subject/provenance/class/raw/no-export/kind/generation/
  attachment facts under the volume lock and the host resource controller
  re-checks IDs/name/generation and live/cached lease gates before calling the
  operation-scoped stord restore with `require_detached`, `require_exists`, and
  `expected_generation` additive proto fences. Stord requires the backend to
  advertise `supports_verified_snapshot_restore()` (default false; local opts
  in) and refuses other backends with `SNAPSHOT_UNSUPPORTED_BACKEND` before
  probe, claim insertion, or byte copy. Stord persists durable
  `snapshot_restores` pending/committed claims (committed records retained for
  7 days; expired committed claims are treated as absent on probe and lazily
  pruned/reclaimed on begin, forcing fresh qualification, while pending claims
  are never pruned or expired) bound to snapshot xattr identity and enforcing
  the 255-byte snapshot cap and `1..=i64::MAX` generation bound. Pending replay
  with a missing or changed/empty identity fails closed rather than inferring
  success, verified restore opens the canonical snapshot with
  `O_NOFOLLOW|O_CLOEXEC|O_NONBLOCK`, proves `user.chv.snapshot.identity` on the
  same descriptor copied, refuses symlink/non-regular destinations and
  artifacts, creates its temporary exclusively with `create_new` +
  `O_NOFOLLOW` (unlinking a stale regular temp before exclusive retry, never
  truncating or following it), and reuses cancellation-safe temp
  cleanup/atomic rename; legacy restore is byte-for-byte unchanged when the
  Core fences are absent/zero.
  **Capacity/size boundary:** `StatVolumeSnapshot` proves existence only, not
  snapshot size or destination capacity, so Core restore performs no
  accept-time capacity/size qualification and surfaces filesystem exhaustion
  (`ENOSPC`/`EDQUOT`) at runtime through the copy refusal mapping. Tests cover
  Core validation/store/migration/fixture preservation, stord
  claim/upgrade/pruning/replay/identity/symlink/atomic-cleanup and legacy
  preservation, agent adapter/handler/status/projection/runtime/resource paths,
  control-plane lifecycle/authority/replay/qualification/refusal/marker paths,
  orchestrator dispatch provenance/pre-send refusal/response-loss/status and
  copy-lane exclusion, CP store replay, and BFF route/mutation generation
  parsing/validation, including capability-precheck, commit-persistence-failure
  pending replay, session-appearing races, generation boundaries, exclusive
  temp hazards, distinct dispatch-node routing, and pre-send store-error
  bounded retry. Docs: updated
  `docs/specs/ops/legacy-authority-retirement.md` (row 3 remains
  **Open — local detached raw qualification**),
  `docs/specs/ops/mode-feature-matrix.md`,
  `docs/specs/adr/050-retire-legacy-authority.md`,
  `docs/specs/cellhv-core-journal-executor.md`,
  `docs/design/row-3-volume-restore.md`,
  `docs/design/issue-379-storage-class-dispatch.md`, `docs/OPERATIONS.md`,
  `docs/DEPLOYMENT-ARCHITECTURE.md`,
  `docs/runbooks/volume-snapshot-restore.md`, `docs/examples/controlplane.toml`,
  `docs/release/current-status.md`, and historical qualifiers in
  `docs/design/issue-378-accept-time-volume-op-rejection.md` and
  `docs/analysis/2026-12-08-smb-vmware-exit-chv-assessment.md`.
  This entry makes no KVM or release-qualification claim.
- **Core-managed VM snapshot restore — row 4, narrow stopped-VM artifact
  qualification.** This post-cut work is on `main` after the rc.23 cut and is
  **not in `v0.4.0-rc.22` or `v0.4.0-rc.23`**. `RestoreSnapshot`
  (`POST /v1/vms/snapshots/restore` / legacy lifecycle `RestoreSnapshot` RPC)
  now has a Core-journaled VM-subject path for a **stopped VM only**: desired
  power `Stopped`/`Created`, observed runtime absent/NULL or exact
  `Stopped`/`Created`/`Shutdown`, a positive caller-observed
  `expected_generation` fitting `1..=i64::MAX` and matching the VM's current
  desired generation, strict safe VM id, structurally validated snapshot path,
  and a confined snapshot artifact directory. The operation is journal-only
  (no desired-state or generation bump) and records `expected_generation`,
  `desired_generation`, and `dispatch_node_id`. Authority is explicit and
  fail-closed: exact `legacy` authorizes via durable VM authority, preserves
  historical request-node acceptance, and dispatches to the effective VM
  placement node (`dispatch_node_id` NULL falls back to
  `vm_desired_state.target_node_id`, then `live_vms.node_id`) on the historic
  direct-CH path while
  journaling `expected_generation = NULL` (the additive field is ignored
  there and the legacy stale-generation check is preserved), exact
  `core-managed` enters the Core path, and missing/NULL/`core-native`/unknown
  authority refuses before journaling or side effects; replay lookup precedes
  validation/probes/power gates, uses the operation-id and natural
  `(vm, source, expected_generation)` keys with ambiguity conflict, returns
  terminal `Succeeded` without probes/writes, refuses `Failed/NODE_REMOVED`,
  reuses retryable operations, and conflicts other terminal states. The BFF
  route reads `snapshot_id` and optional `expected_generation` (not `vm_id`;
  the VM is derived from the stored snapshot row), rejects malformed/
  out-of-range values before dispatch, propagates mutation-service
  `BadRequest`/`Conflict` errors typed (HTTP 400/409), rejects a final
  artifact symlink for restore, and keeps the owner/health/running gates
  (`health_status = "Unknown"` and `Running`/`Starting`/`Resuming`
  rejected). **The Web UI sends
  no `expected_generation`, so Core-managed UI restore fails closed; API
  callers must supply the positive matching value.** Additive proto fields
  add `RestoreSnapshotRequest.expected_generation = 5` and
  `CORE_OPERATION_KIND_RESTORE_SNAPSHOT = 10`; the Core model adds VM-subject
  `OperationKind::RestoreSnapshot` (ordinary running-interrupted
  `InspectRequired` policy) and journal-only `MutationCommand::RestoreSnapshot`
  with additive migration `0013_restore_snapshot_operation.sql` (preserves
  existing rows/order and five indexes; immutable-migration fixture hash
  updated; no standalone Core snapshot table). The agent handler validates
  target node/expected generation/safe VM id, adapts to Core with a
  replay-stable expected version, submits/waits for the terminal ack, maps
  `GetOperationStatus` to a VM subject, and projects the operation as a
  journal-only VM no-op. The orchestrator resolves restore-snapshot authority
  fail-closed, refuses mode mismatches and non-empty-source violations, passes
  `expected_generation`, reconciles lost Core responses without redispatch,
  polls empty acks, keeps pre-send/store-read refusals in bounded retry, and
  keeps Core restore rows in the Core observation family and out of the legacy
  copy lane. At runtime, the snapshot artifact under
  `{runtime_dir}/vms/{vm_id}/snapshots` is confined with no symlink ancestors/
  leaf and bounded regular `config.json`/`state.json`/`memory-ranges`, and the
  snapshot config is cross-checked against the persisted `vm-config.json`
  through a strict duplicate-key-free Cloud Hypervisor v53 allowlisted
  normalizer (defaults/ranges, device IDs, disk/payload/device sections,
  authorized absolute paths, and symlink-free path components) before any
  marker write or VMM effect. Durable atomically-written `restore-marker.json`
  phases (`restore_intent`, `restored_paused`, `resuming`, strict JSON,
  symlink-refusing reads/writes) make retries/start recovery explicit; the
  runtime validates persisted config/existing marker, stages a private
  0700/0400 copy of the three artifacts, spawns a fresh VMM with
  `--no-shutdown --api-socket` and no `/vm.create`, proves no live VMM before
  stale-socket cleanup (`RESTORE_VMM_ALREADY_RUNNING`), retires a dead tracked
  console generation, uses no-follow stderr logs and an atomic no-follow
  pidfile, calls `PUT /api/v1/vm.restore` with `resume: false` against the
  staged copy (marker stores the canonical original path), requires exact
  `Paused` (`Created`/other states are refused), acquires the console, writes
  `restored_paused` before registering ownership, and removes the staging
  copy; failure or cancellation tears down child/socket/pid/staging and rolls
  the marker back, leaving `restore_intent` retryable. Controlled resume writes
  `Resuming` before `vm.resume`, waits up to 5 s for `Running`, confirms boot,
  clears the marker, and ensures vsock; start recovery revalidates live marker
  snapshot path/config before resume/convergence, re-validates/re-restores
  dead phases, and refuses dead `resuming` (`RESTORE_MARKER_RESUMING_DEAD`)
  without cold-booting; stop/delete clear the marker. **This is structural/config validation only: no snapshot-integrity,
  memory, device, or firmware compatibility qualification and no KVM/lab/
  release qualification is claimed.** Tests cover Core validation/store/
  migration/fixture, adapter/handler/status/projection/legacy-preservation,
  control-plane lifecycle authority/replay/qualification/refusal/stopped and
  power gates, orchestrator dispatch/provenance/pre-send/response-loss/status/
  copy-lane, CP store replay, BFF generation/path validation, and runtime
  marker/fresh-restore/recovery/resume/stop-delete-clear paths (including
  private staging cleanup, exact-`Paused`/`Created` rejection, custom
  serial/vsock cleanup, cancellation rollback/teardown, stale console
  retirement, no-follow log/pidfile behavior, unconfined/invalid-marker
  refusal, and live marker snapshot revalidation). Docs: added
  `docs/design/row-4-vm-snapshot-restore.md`; updated
  `docs/specs/ops/legacy-authority-retirement.md` (row 4 remains
  **Open — narrow stopped-VM artifact qualification**),
  `docs/specs/ops/mode-feature-matrix.md`,
  `docs/specs/adr/050-retire-legacy-authority.md`,
  `docs/specs/cellhv-core-journal-executor.md`, `docs/OPERATIONS.md`,
  `docs/runbooks/vm-snapshot-restore.md`, `docs/runbooks/audit-outbox.md`,
  `docs/runbooks/README.md`, `docs/runbooks/backup-artifact-restore.md`,
  `docs/DEPLOYMENT-ARCHITECTURE.md`, `docs/release/current-status.md`, and
  historical qualifiers in
  `docs/design/issue-378-accept-time-volume-op-rejection.md` and
  `docs/analysis/2026-12-08-smb-vmware-exit-chv-assessment.md`.
- **Core-managed standalone volume snapshot delete (#1103).** Detached,
  lease-clean standalone `data` volumes on the local carrier family can delete
  named snapshots through a Core-journaled `DeleteVolumeSnapshot` operation
  (additive migration `0009_delete_volume_snapshot_operation.sql`). Accept
  resolves explicit `legacy`/`core-managed` authority from the durable volume
  row, requires a positive caller-observed `expected_generation`, proves the
  named snapshot exists through the read-only `StatVolumeSnapshot` RPC, and
  refuses non-local classes, attached volumes, live leases, export provenance,
  and missing/unknown authority before journaling. Replays converge on the
  journaled operation (terminal non-success is not converted to success). The
  agent adapter/runtime and stord execute an operation-scoped delete with
  durable pending/committed deletion records and quarantine/identity checks so
  a lost unlink response can be reconciled without reporting success for a new
  operation; the path never closes the volume, releases its lease, or destroys
  its carrier. Legacy direct-stord deletion keeps its NULL-generation and
  synchronous submit-ack behavior. **Scope is the local carrier family only;
  non-local classes remain refused on core-managed nodes and legacy-only.**
- **Core-managed standalone volume create — row 1, local-only qualification.**
  Standalone `CreateVolume` on a core-managed node is now routed through a
  Core-journaled operation instead of the legacy direct-stord path, qualified
  for **backend class `local` only** (`raw` `data` volumes with no NFS export
  linkage, safe volume/owner IDs, positive size within `MAX_VOLUME_BYTES`/`i64`
  bounds). **Non-local classes (`lvm`, `ceph`, `iscsi`, `nfs`) remain
  unsupported on core-managed nodes and legacy-only** — this is not all-class
  retirement. The BFF keeps sole create-producer ownership (the CP lifecycle
  create shim stays closed) and resolves node authority fail-open: missing/NULL
  authority is treated as `legacy` to preserve pre-#378 nodes, explicit
  `legacy` keeps the direct-stord path, explicit `core-managed` enters the
  qualified Core create, and explicit `core-native`/unknown values fail closed
  before journaling. Core-managed and legacy creates persist an authority
  marker on the operation row; pre-marker rows are implicitly legacy-accepted,
  dispatch historically on legacy/NULL nodes, and refuse with
  `VOLUME_CREATE_AUTHORITY_MISMATCH` on a core-managed node; Core-managed non-local/qcow2/NFS-export linkage
  is refused before any `volumes`/desired-state/operation insert; legacy create
  behavior for all classes is unchanged. The CP `CreateVolume` arm resolves
  authority the same way (NULL as legacy; pre-marker rows are implicitly
  legacy-accepted, dispatch on legacy/NULL nodes, and refuse on core-managed
  nodes), refuses a replay after a mode change, derives owner/kind/class/
  size/image/migratable provenance from durable `volumes` rows for
  core-managed creates, re-validates local/raw/no-export/data qualification
  before dispatch, and preserves legacy NFS fact resolution. Only a
  core-managed-marked `CreateVolume` participates in Core ack/observation;
  legacy and pre-marker rows keep the bounded lifecycle retry path, including
  pre-send NFS `AccessDenied` (`NFS_UID_MISMATCH`). The agent adapter validates and translates to Core
  `MutationCommand::CreateVolume` before journaling and submits/waits for the
  terminal ack; `GetOperationStatus` maps the new operation to a volume subject;
  projection records the observed volume generation and clears any cached
  handle without touching the VM axis. Core store adds additive migration
  `0010_create_volume_operation.sql` (no standalone Core volume table — the
  journaled operation is the Core authority record; CP rows remain cluster
  metadata/intent and agent cache is node observation). The Core runtime
  re-validates command/subject/provenance/class/size/NFS/image constraints and
  calls `HostResourceController::provision_volume`; `AgentResourceController`
  validates and forwards to a new stord provision-only `CreateVolume` RPC. Stord
  validates class/local/canonical locator/options/allowlist/size/operation
  identity before side effects, serializes create against other volume
  mutations with a per-volume gate, and uses durable
  `Started`/`Pending`/`Committed` volume-mutation claims keyed by operation ID +
  volume ID + mutation kind with parameter binding; first attempts require
  artifact absence, `Pending` recovery probes exact existence/size and fails
  closed on ambiguity, and committed replay returns success only for identical
  parameters. Local provisioning creates the exact-sized raw `{volume_id}.img`
  carrier with exclusive/no-follow semantics and leaves no open session or
  lease. Tests cover Core validation/migration/fixtures, BFF accept/refuse for
  local vs non-local and legacy preservation, CP authority/provenance/
  qualification/mode-change refusal/dispatch, agent adapter/handler/projection,
  runtime validation/subject mismatch/failure mapping, stord claim/replay/
  crash-recovery/absence/size/concurrency/no-session/no-lease, contract rows,
  and immutable migration checksums. Docs: updated
  `docs/specs/ops/legacy-authority-retirement.md` (row 1 remains Open for
  non-local classes), `docs/specs/ops/mode-feature-matrix.md`,
  `docs/specs/cellhv-core-journal-executor.md`,
  `docs/design/issue-513-volume-create-api.md`,
  `docs/design/issue-379-storage-class-dispatch.md`,
  `docs/specs/adr/050-retire-legacy-authority.md`,
  `docs/OPERATIONS.md`, `docs/specs/ops/chvctl-cli-spec.md`, and
  `docs/release/current-status.md`.
- **Core-managed standalone volume resize — row 16, local detached raw
  growth-only qualification.** Standalone `ResizeVolume` (`POST /v1/volumes/mutate`
  `action = "resize"` / legacy lifecycle `ResizeVolume` RPC) on a core-managed
  node is now routed through a Core-journaled operation instead of being
  accepted and refused at the agent. Qualified **only** for detached local raw
  `data` standalone volumes with no NFS export linkage, safe volume/owner IDs,
  positive bounded growth-only sizes (`new_size_bytes > current capacity_bytes`),
  and a positive caller `expected_generation`; status: **Open — local detached
  raw growth-only qualification**. **Non-local classes (`lvm`, `ceph`,
  `iscsi`, `nfs`), qcow2/unknown images, and attached volumes remain refused
  on core-managed nodes and legacy-only** — this is not all-class/all-case
  retirement and the legacy resize path preserves those behaviors unchanged.
  The BFF mutation trait/resize route accept optional `expected_generation`
  (required positive for Core, optional for legacy) and refuse
  unqualified/stale requests before any journal, marker, or capacity side
  effect; the control plane resolves missing/NULL authority fail-open as
  `legacy` (pre-#378 compatibility) and recognizes explicit `legacy`/
  `core-managed` authority (explicit unknown/`core-native` authority and mode
  changes refuse before journaling/dispatch), derives provenance only from
  durable `volumes`/desired-state/node facts, and re-validates
  class/raw/detached/no-export/data/growth/generation before dispatch. CP
  migration `0102_volume_resize_operation_identity.sql` adds
  `resize_operation_id` to `volume_desired_state`; resize acceptance/replay
  persists and revalidates `expected_generation`, `set_volume_resize`/PATCH
  guards prevent stale or other-operation acks from clearing/overwriting newer
  markers or capacity, and owner-guarded completion updates capacity only
  monotonically on matching success. Additive proto fields carry durable
  provenance to the node; Core additive migration
  `0011_resize_volume_operation.sql` extends operation kind/subject CHECKs for
  `ResizeVolume` with no standalone Core volume table. The agent adapter maps
  `ResizeVolume` to Core `MutationCommand::ResizeVolume` pre-journal, the
  handler submits/waits for terminal ack, `GetOperationStatus` maps the new
  kind, and the Core runtime re-validates subject/provenance/class/size/
  growth/generation oracles/durable attachment before calling
  `HostResourceController::resize_volume`; projection records the observed
  volume generation without creating a VM-axis projection/session. Stord
  reuses durable `volume_mutation_claims` kind `resize` with a per-volume
  mutation gate and parameter digest binding operation + volume + locator +
  expected old size + new size + canonical options; it rejects open/ambiguous
  sessions, validates the canonical local `{volume_id}.img` locator with
  no-follow semantics, probes exact old size on first attempt, grows only to
  exactly the requested size with file+parent sync/durability, commits pending
  recovery only on exact new-size artifact with no `.part` sibling (otherwise
  fails closed), and aborts the pending claim on reported backend failure. The
  legacy session-first attached resize path is unchanged when additive Core
  fields are absent. Tests cover Core validation/migration/fixtures and
  migration rewrite preservation, BFF/CP qualification/refusal/expected-
  generation/accepted operation/outbox/marker/stale-ack guards, orchestrator
  dispatch provenance/backfill/failure/authority-mode/durable-qualification
  refusal, agent adapter/handler/status/projection/runtime/mock, stord
  claim/digest/concurrency/open-session/`.part`/pending-recovery/backend-
  failure/detached-local resize and legacy preservation, route boundary
  parsing, and immutable migration checksums. Docs: updated
  `docs/specs/ops/legacy-authority-retirement.md` (row 16 remains
  **Open — local detached raw growth-only qualification**),
  `docs/specs/ops/mode-feature-matrix.md`,
  `docs/specs/cellhv-core-journal-executor.md`,
  `docs/specs/adr/050-retire-legacy-authority.md`,
  `docs/design/row-16-volume-resize.md`, and `docs/OPERATIONS.md`.

### Changed
- **Legacy authority deprecation/migration/rollback guidance (docs only, #1050
  row 15).** Post-cut docs update on `main` (unreleased; not a published-release
  claim): added operator guidance in `docs/install/upgrade.md` and
  `docs/specs/ops/mode-feature-matrix.md` and rollback wording in
  `docs/specs/ops/compatibility-matrix.md`. `authority_mode = "legacy"` remains
  deprecated/frozen, single-host compatibility-only with the [ADR-050](docs/specs/adr/050-retire-legacy-authority.md)
  cluster-1.0 gates off, and is not a supported target for new features,
  multi-host, or rollback. Existing legacy nodes transition through the
  checksum-bound NodeCache import/cutover (`cellhv-nodecache-migration` /
  `StartupTransaction`), not a raw config edit, and a raw flip leaves
  legacy-only VMs unmanaged/refused. Package upgrade remains forward-only,
  downgrade/rollback is unqualified, `legacy` is not a supported rollback
  target for Core-managed nodes/features, flipping config does not revert Core
  state, and state depending on a newer schema is roll-forward-only for
  pre-removal binaries (keep `/var/lib/chv` and `/etc/chv` data/backups). No
  removal date is recorded; `#1050` remains OPEN/NO-GO and the 2027-06-30
  target remains a gate that may slip only by ADR-050 amendment. Row 15 remains
  Open; no code, config, capability-token, release-status, qualification, or
  removal change is made.

### Fixed
- **Bare-install control-plane CA validation ordering (#1246).** The control
  plane now reads the mandatory node CA material before the optional
  `[http_tls]` listener certificate, so a packaged bare install without any
  certificate files fails closed with the contracted
  `failed to read CA certificate` validation instead of masking it with an
  optional edge-certificate read error. Added a real-binary startup test for
  the error ordering.
- **Never-materialised boot-volume reclamation after failed VM create (#974, post-rc.23).**
  When a VM create terminally fails, a boot volume carrying the immutable
  same-transaction create-operation marker is now automatically reclaimed
  only if every safety guard proves it never materialised: the control plane
  reserves a fresh generation, transitions the volume to the Option A
  tombstone (`Deleting`), and journals one deterministic `DeleteVolume`; the
  standard `DeleteVolume` lifecycle removes any existing/partial artifact at
  the exact create locator and retains the tombstone/history after success.
  Unmarked/legacy rows keep the existing #1015 release behavior, while
  observed/materialised outcomes, `BOOT_DID_NOT_EXECUTE`, any lease row,
  competing/dependent operations or attachments, and backup references fail
  closed and remain repair-visible. Boot-kind reclaim is limited to explicit
  Core-managed nodes with upgraded node agents/Core runtimes, which reject
  unmarked boot deletes fail-closed; upgrade node agents/Core runtimes before
  the control plane emits create-reclaim operations. Adds additive CP
  migration `0118_volume_create_operation_identity.sql` (no Core migration);
  unit/integration tests only — not yet lab/KVM-qualified.
- **nginx multi-node console routing and installer rerun preservation (#1347).**
  `scripts/install.sh` now routes `/ws/vms/{node_id}/...` through
  `map $request_uri $ws_backend` + `proxy_pass http://$ws_backend` (path rewrite
  preserving query args and WebSocket headers) in both TLS and plaintext site
  templates instead of a hardcoded `127.0.0.1:8444` upstream. Per-node mappings
  live in `/etc/nginx/conf.d/chv-console-backends.conf`, created once with a
  single-host loopback default and never overwritten on installer reruns. The
  packaged/example nginx configs share the same routed console contract and
  mapping docs; the control-plane/all-in-one banners and docs explain multi-host
  mapping, the ADR-029 management-network/firewall trust boundary, the
  required `IP:port` literal map values (no nginx resolver is configured, so
  hostnames fail with 502 `no resolver defined`), and PCRE map-key escaping
  over raw `$request_uri` (escape `.` for installer-minted node ids and all
  PCRE metacharacters for other hand-minted ids, validating with `nginx -t`;
  percent-encoded variants fall through to default). Tests include a live
  nginx routing contract
  against mock upstreams in addition to generated TLS/plaintext config and
  rerun-preservation checks (no new ports, no console bind changes, and #1348
  cross-host relay remains separate).
- **Remote-node console boot logs and proxied console URLs.** `get_vm_console`
  now retrieves boot logs from the owning node's agent console listener using
  a domain-separated, short-lived, read-only, single-use `chv:console-log` JWT
  (`aud = "chv:console-log"`, 5-second clock-skew leeway with `nbf`
  validation when present), tries `agent_ws_address`, then
  `agent_advertise_addr`, then `agent_grpc_address` using the first parseable
  usable endpoint and skipping blank or unparseable values (paths stripped;
  explicit http/ws port 80, https/wss port 443, scheme-less 8444), reads the
  JSON body with a bounded 2 MiB cap, and maps all
  owning-agent transport/HTTP/JSON/size failures to a typed
  `CONSOLE_ROUTE_UNAVAILABLE` 503 instead of silently falling back to a local
  file. Owning-agent responses must also carry a `vm_id` string matching the
  requested VM; missing or mismatched values use the same typed 503. Each minted
  console ticket (both `chv:console-log` and interactive `chv:console`) carries
  a unique per-mint `jti` nonce so two tickets issued for the same VM/user/
  audience within the same second are distinct and both remain single-use
  rather than colliding in the agent replay cache. Removed nodes, nodes with at
  least one nonblank endpoint column but no parseable usable endpoint, and
  `tcp` (or other non-`unix`) nodes without a parseable endpoint are refused
  with the same typed 503 and never read a stale local log. Absent/deleted VMs
  return `404` for admins and the VM owner; non-admin non-owners receive `403`
  because the
  ownership check runs first. The local runtime directory is only a fallback
  for legacy node-less VMs or live `agent_transport = 'unix'` nodes with all
  endpoint columns blank, and local fallback reads are bounded to a 256 KiB
  tail. Missing or blank `agent_ws_address` values now resolve to the normal
  proxied console URL (`/ws/vms/{node_id}/{vm_id}/console`) rather than
  failing the request, and scheme-prefixed addresses are normalized for
  direct console URLs and log origin resolution. The agent adds an
  authenticated, bounded `GET /vms/{vm_id}/console-log` endpoint on its
  console listener that rejects interactive console tickets and replayed log
  tokens. Multi-host boot logs require each remote node to set `agent.toml`
  `console_bind` to a management-reachable address/port (default remains
  `127.0.0.1:8444` pending #1348) and a non-default console port encoded in
  `agent_ws_address` because the advertise/grpc fallbacks assume 8444;
  multi-host installer/nginx defaults and per-node mapping remain tracked in
  #1348/#1347. The console listener is plain HTTP/WS only (no built-in TLS;
  TLS/WSS must be terminated by an external proxy/LB) and must be restricted
  to the trusted management network.
- **WebUI CSP allows SvelteKit's inline bootstrap (#1345).** The control
  plane now computes the SHA-256 hashes of inline `<script>` content from
  `index.html` once at startup and adds them to `script-src` on HTML shell
  responses (`/`, `/index.html`, percent-encoded equivalents, nested
  directory indexes, any `text/html` fallback response, the SPA fallback,
  and conditional `304` responses for those HTML routes), without using
  `'unsafe-inline'`; non-HTML asset `304`s keep the base CSP, and replacing
  the UI tree on disk requires a restart to recompute the hashes. API and
  health responses keep the base CSP, and the screenshot edge proxy no
  longer strips the CSP header as a workaround. The reference and
  packaged nginx examples are proxy-only (nginx is scoped to the `/ws/`
  console proxy; basic WebUI/API access can use binary `[http_tls]`), and
  the packaged WebUI smoke also renders the login page in Chromium through
  the TLS edge with no CSP violations.
- **Snapshot descriptions and truthful memory metadata (Refs #1245).** The
  snapshot create dialog now sends descriptions, and the WebUI plus
  `chvctl vm snapshot list` display them. Removed the misleading "Include
  memory state" UI toggle and `chvctl --includes-memory` flag. The BFF now
  derives `includes_memory` from observed VM state (including paused/live VMs)
  and no longer emits the running-VM memory-exclusion warning.
- **Core-managed VM status truthfulness (#799).** Added the additive
  `VmStateReport.observed_power_state` field and nullable
  `vm_observed_state.observed_power_state` column. Core-managed agents now
  report real hypervisor observations (keeping health `Unknown` when
  unmeasured), persist lifecycle observations to Core through the bound
  authority, and the BFF qualifies authority `Failed`/`Pending`, explicit
  observed power, legacy health observation, and desired state in that order
  across list/detail/sidebar/overview/metrics/cluster/action paths. Header,
  list, sidebar, console, and actions now agree, and Start/Run is disabled
  when the VM is observed Running. Legacy unknown-health behavior remains
  preserved.
- **Qualification recovery expectations after rc.22 (#1100).** The `main`
  harness now settles/reaps the m4.5 Leg G create-time VMM and proves LV OFD
  lock availability before out-of-band seeding; tests #1057 automatic
  destination cleanup and durable source `FAILED` rehydration in m4.6 N9 and
  m4.7 F5; resolves m4.7 F2's durable `InspectRequired` operation before a
  retry; and waits deterministically for receiver listeners. This is
  qualification tooling only. rc.22 remains non-qualifying and a successor RC
  is required.

## [0.4.0-rc.23] - 2026-12-17

> **Post-publication qualification result:** exact-tag real-KVM run
> [50303508733](https://github.com/o3kio/chv/actions/runs/50303508733) passed
> 6/6 and exact-tag fresh-host run
> [50313279730](https://github.com/o3kio/chv/actions/runs/50313279730) passed
> 4/4 on the immutable rc.23 tag. A clean install of the published tarball on
> the nested-KVM test host `dev` began at `2026-12-18T15:00:19Z` (installer
> completion banner at `15:00:53Z`) and opened the 21–30 day Stage C window.
> Day 1's #857 create → start/stop/start → delete drill passed with guest-boot
> proof and disclosed residuals
> ([record](docs/evidence/production-readiness/v0.4.0-rc23/clean-install-day1.md)).
> The window is open, not complete; rc.23 remains unqualified until it
> completes and the stable promotion gates pass.
>
> Corrective successor on the frozen `release/0.4` branch. `v0.4.0-rc.22`
> remains non-qualifying after exact-tag run 50099726769 failed (3/6); its
> immutable tag is not moved. This candidate carries the #1104 startup
> reclamation race fix and the #1100 qualification-harness corrections needed
> for a successor exact-tag lane. **Window restart: yes** — a new 21–30 day
> Stage C window must open from a clean install of rc.23 only after both
> exact-tag lanes pass; no qualification is claimed by publication. The
> post-publication result above records both lanes passing and the clean
> install opening the window; it does not qualify rc.23.

### Fixed
- **Agent startup orphan reclamation race (#1104).** Adoption now opens each
  tracked VM's `console.log` synchronously before `adopt_running_vms` returns.
  A deferred async open could bump an adopted runtime directory's mtime past
  the startup timestamp and make the projection-less orphan pass skip it as a
  post-start create. This also removes the intermittent CI failure in
  `core_managed_dead_adopted_pid_is_released_and_reclaimed`.

### Release engineering
- **Qualification recovery expectations after rc.22 (#1100).** The harness now
  settles/reaps the m4.5 Leg G create-time VMM and proves LV OFD lock
  availability before out-of-band seeding; follows #1057 automatic destination
  cleanup and durable source `FAILED` rehydration in m4.6 N9 and m4.7 F5;
  resolves m4.7 F2's durable `InspectRequired` operation before a retry; and
  waits deterministically for receiver listeners. This is qualification
  tooling only and does not change product behavior or qualify rc.22.

## [0.4.0-rc.22] - 2026-12-17

> **Post-publication qualification result:** exact-tag run
> [50099726769](https://github.com/o3kio/chv/actions/runs/50099726769)
> completed `failure`: m4.3, m4.4, and m4.8 passed; m4.5, m4.6, and m4.7
> failed. rc.22 is therefore **non-qualifying**, fresh-host was withheld, and
> no Stage C window may open on it. The statement below that a window must
> open from a clean rc.22 install is superseded: qualification-harness
> corrections require a successor RC and cannot rewrite this immutable tag's
> result.
>
> Corrective blocker backport on the frozen `release/0.4` branch.
> `v0.4.0-rc.21` is published but **blocked and unqualified**: its tag contains
> only the changelog text and the m4.3 VMM-wait harness change, not the
> Core-migration or credential-provisioning fixes that its changelog claims.
> The rc.21 tag is immutable and is not moved. **Window restart: yes** — a new
> 21–30 day Stage C window must open from a clean install of rc.22.

### Fixed
- **Core-managed agent startup after per-node credential enrollment
  (#1054 follow-up, #1096).** Enrollment records the node-local
  `node_credential_path` in `cache.json`. The Core startup importer mirrors
  the cache with `deny_unknown_fields`, so a cache written by a
  post-enrollment agent was rejected with
  `Migration(Malformed("unknown field node_credential_path"))` before the
  node could report observed state. The importer now accepts and validates
  the path while continuing to keep the credential itself outside Core. This
  is the code fix that the rc.21 tag was supposed to carry and did not.

### Release engineering
- **Qualification harness provisions credential encryption (#1095).** `deploy.sh`
  now generates a per-deployment root-only `0600` 64-hex key, writes
  `[secrets] credential_encryption_file` into the control-plane config, and
  fails closed unless the control plane logs the dedicated key-file source.
  Without it, enrollment fails closed because #1054 requires encrypted
  per-node credential storage; the rc.21 exact-tag lane failed every scenario
  at enrollment for this reason. This is lane tooling only, with no product
  behavior or qualification-claim change.
- **m4.3 second-start VMM assertion waits for execution (#1098).** Carried
  forward from rc.21: the Leg A second-start check now waits for the fresh
  persisted CH pid, a live process, and exactly one cloud-hypervisor before
  asserting, instead of treating desired `power_state=Running` as execution.

## [0.4.0-rc.21] - 2026-12-17

> **Correction recorded with rc.22:** the immutable rc.21 tag does not contain
> the #1096 Core-migration fix or the #1095 credential-provisioning harness
> change described below; only the #1098 m4.3 harness change is present. rc.21
> therefore has the same #1054 startup blocker as rc.20 and is not a viable
> stable base. The text below is preserved as the original, incorrect rc.21
> release record.
>
> Blocker backport on the frozen `release/0.4` branch. `v0.4.0-rc.20` remains
> published but is **not qualified and is not the stable base**: its
> Core-managed agent cannot start after per-node credential enrollment. The
> rc.20 tag is immutable and is not moved. **Window restart: yes** — a new
> 21–30 day Stage C window must open from a clean install of rc.21.

### Fixed
- **Agent startup orphan reclamation race.** Adoption now opens each tracked
  VM's `console.log` synchronously before `adopt_running_vms` returns. A
  deferred async open could bump an adopted runtime directory's mtime past the
  startup timestamp and make the projection-less orphan pass skip it as a
  post-start create. This also removes the intermittent CI failure in
  `core_managed_dead_adopted_pid_is_released_and_reclaimed`.
- **Core-managed agent startup after per-node credential enrollment
  (#1054 follow-up).** Enrollment records the node-local
  `node_credential_path` in `cache.json`. The Core startup importer mirrors
  the cache with `deny_unknown_fields`, so a cache written by a
  post-enrollment agent was rejected with
  `Migration(Malformed("unknown field node_credential_path"))` before the
  node could report observed state. The importer now accepts and validates
  the path while continuing to keep the credential itself outside Core.

### Release engineering
- **Qualification harness provisions credential encryption.** `deploy.sh`
  now generates a per-deployment root-only `0600` 64-hex key, writes
  `[secrets] credential_encryption_file` into the control-plane config, and
  fails closed unless the control plane logs the dedicated key-file source.
  This matches the installer/postinst contract after #1054 made enrollment
  require encrypted per-node credential storage; it does not change product
  behavior or qualification claims.
- **m4.3 second-start VMM assertion waits for execution.** The Leg A
  second-start check polled desired `power_state=Running` and immediately
  counted cloud-hypervisor processes. Because the desired-state flip is
  acceptance rather than execution, a healthy asynchronous spawn could be
  reported as a failure. The harness now waits for the fresh persisted CH
  pid, a live process, and exactly one cloud-hypervisor before asserting.
## [0.4.0-rc.20] - 2026-12-17

> Published 2026-12-17 as a GitHub pre-release from the signed
> `v0.4.0-rc.20` tag at `6ed50f1b35a6a5fddb30ee2acc4fc59774239491` on
> `release/0.4` (tag object `275e30f88bc4a9eb52e8fb61aa74729457cb5ac8`).
> `releases/latest` remains `v0.3.0`. The candidate is **blocked and not
> qualified**: after per-node credential enrollment, its Core-managed agent
> rejects the node-local `node_credential_path` while importing `cache.json`
> and exits before reporting observed state. Its tag is immutable and is not
> moved; `v0.4.0-rc.21` is the successor. Exact-tag lane results and the
> artifact-specific support matrix are release evidence, not claims inherited
> from earlier candidates.

### Security
- **Per-node control-plane → agent credentials (#1054).** Enrollment and
  certificate rotation now mint an opaque 256-bit agent credential bound to one
  node id and audience `chv:agent:<node_id>` with a monotonic per-node epoch,
  committed atomically with the node row/certificate serials and returned once
  in additive `EnrollmentResponse`/`RotateNodeCertificateResponse` fields. The
  control plane stores encrypted ciphertext in the new
  `node_agent_credentials` table (migration `0100`, protected by the existing
  credential-encryption key; unavailable-key failure happens before bootstrap
  token consumption or certificate minting) and resolves/decrypts the active
  credential for each dispatch and pooled-channel reuse. The agent persists it
  as `node-credential.json` (mode `0600`) inside the enrolled identity
  generation, never in `cache.json`, validates mode/node/audience binding, and
  rejects node A's credential on node B. Rotation replaces the credential id
  and evicts only that node's pooled channel; revocation (including whole-node
  certificate containment in the same transaction) retires only that node's
  active credentials, records revoked credential ids in BFF responses/audit
  events, and fails closed without falling back to the shared token. Multi-host
  enrollment/dispatch requires the per-node credential and never sends the
  legacy shared `x-chv-agent-token`; the legacy token remains only a single-host
  compatibility fallback for nodes/agents without a per-node credential. Audit
  metadata records non-secret `peer_node_id`/`certificate_serial`/
  `node_credential_*` binding evidence derived server-side from the active
  credential row keyed by the transport-verified peer (client headers cannot
  fabricate it) and never the secret; explicit-serial revocation retires the
  active credential atomically only for the current client/server serial.
  Multi-host remains `[CODE-SUPPORTED, UNQUALIFIED]`; no qualification tier
  changes.
- **Firmware overrides are explicit and recorded (#1032).** `scripts/install.sh`
  no longer picks up `/root/CLOUDHV.fd` merely because it exists; that path is
  now ignored with a warning unless the operator opts in with
  `INSTALL_CHV_FIRMWARE_OVERRIDE`. Once that variable is set, a missing,
  symlinked, non-regular, or unreadable source is fatal instead of silently
  falling back to the pinned download. An explicit override is still installed
  through the unlink/exclusive-descriptor writer, but its size and SHA-256 are
  recorded and compared with the architecture pin. Every installed firmware
  (override, pinned download, or kept pinned artifact) now writes root-owned
  `/etc/chv/firmware-provenance.json` (not the `chv`-writable
  `/var/lib/chv`) with `source`, `source_path`, `size_bytes`, `sha256`,
  `pinned_sha256`, `pin_match`, firmware release/asset/URL, and
  `installed_at_unix`. The payload is staged and digested in a root-only
  directory, and any old record is removed before the firmware is replaced, so
  an abort leaves no stale record beside a new image; the kept-artifact path
  records the values observed through its held descriptor and revalidates that
  inode before and after writing. `/etc/chv` must be a real directory owned by
  the installer (root) and not group/other-writable; an insecure existing
  directory aborts with remediation instead of being silently chowned, and the
  installer no longer lets an earlier `mkdir -p` create it with umask-derived
  ownership/mode. Provenance values must be valid UTF-8, and the tracked
  root-only firmware download temp is removed on every failure and EXIT path.
  Provenance or old-record removal failure aborts the install. Custom firmware
  remains **unqualified**: provenance proves what was installed, not that it
  boots or is supported, and it does not re-pin the firmware release.
- **Qualification artifacts no longer live under the `chv`-owned runtime tree
  (#1033).** Root-run qualification artifacts now default to
  `/var/lib/chv-qual` instead of `/var/lib/chv/qual`, and the harness refuses a
  qualification root, staged binary directory, output/evidence directory, or
  cached base tarball when any path component is not root-owned, is
  group-writable, is other-writable, or is a symlink/non-directory.
  Non-root-owned components are refused even when the current mode looks
  unwritable, because the owner can `chmod` its own entry. Existing
  `/var/lib/chv/qual` caches are not reused: migrated cache content must be
  rebuilt or independently verified after moving; `chown` alone does not make
  previously `chv`-controlled content trustworthy. A reused `--test-dir`,
  `--evidence-dir`, or `QUAL_ARTIFACT_ROOT` is additionally validated
  recursively before the first write: every existing entry must be root-owned,
  not group/other-writable, and not a symlink, so a tree that `chv` could write
  before it was chowned to root is refused rather than written through. The
  candidate's own root:chv-stord 0775 VM runtime dirs under `agent/vms` are the
  one documented group-writable exception (symlinks, foreign ownership, and
  other-writable entries are still refused there).
  Root-generated outputs (`deployment.map`, configs, tokens, baselines,
  `results.tsv`, `summary.md`, logs, and evidence files) are unlinked or
  replaced before they are created, and an empty or dangling cached-base
  symlink is rejected before `tar` can follow it. A clean root-created
  deployment tree remains reusable with `--reuse-test-dir`. See
  [`docs/release/self-hosted-runner-requirements.md`](docs/release/self-hosted-runner-requirements.md#qualification-root-trust-boundary-1033).
- **Default TLS for the Web UI/API/login/console edge (#1055, resolves D7).**
  `scripts/install.sh` now installs nginx as a TLS edge on `:443`
  (TLSv1.2/1.3) with a `:80` 301 redirect to HTTPS, `Strict-Transport-Security`
  when TLS is active, `CHV_COOKIE_SECURE=1` pinned in `/etc/chv/webui.env`,
  and the serial console proxied over `wss://`. It mints a CHV-CA-signed edge
  certificate with SANs for `localhost`, `127.0.0.1`, hostname, and local IPs,
  or validates and copies operator-supplied `INSTALL_CHV_TLS_CERT` /
  `INSTALL_CHV_TLS_KEY` (both required, readable regular files, matching,
  parseable, unexpired PEM, key not world-readable; material never logged) to
  `/etc/chv/certs/edge.{crt,key}` with restricted modes. `scripts/quick-install.sh`
  and the binary-served `[webui]` path get the same TLS default through
  `[http_tls]` on `0.0.0.0:443` (CHV-CA-signed or supplied cert, HSTS emitted
  by the control plane when `[http_tls]` is set, `CHV_COOKIE_SECURE=1` via
  `/etc/chv/webui.env`); the control-plane unit adds `CAP_NET_BIND_SERVICE` so
  the non-root `chv` user can bind `:443`. Secure-cookie handling is unified
  across BFF login/logout and legacy control-plane logout, with truthy env
  parsing. Plaintext requires the explicit, logged
  `INSTALL_CHV_PLAINTEXT_HTTP=1` opt-out on a fresh install (or a preserved
  pre-D7 config on rerun, which is disclosed rather than silently rewritten);
  missing/invalid cert/key material fails closed. Fresh-host/install-sh-leg
  container qualification, packaging tests, nginx examples, and the WebUI
  smoke test now assert the TLS edge, redirect, HSTS, secure cookie, cert
  validity/modes, and `wss://`; the fresh-host lane remains container-tier
  (not bare-metal/production qualification). Installer/smoke/qualification
  curl calls pass credential headers and bodies via stdin or restricted temp
  files instead of argv, bcrypt/htpasswd seed hashing reads passwords from
  stdin, the multi-host control-plane completion banner and docs name the
  role-specific `/etc/chv/pki/cp-server-ca.crt` trust CA, and
  quick-install's edge signing uses a temporary CA serial file (no
  `/etc/chv/certs/ca.srl` side effect).
- **Transactional audit-outbox coverage now includes every audited
  state-mutating route and RPC (#1056).** All audited mutating BFF/operator
  routes, control-plane admin/internal/legacy mutation routes, and 43 gRPC
  RPCs (3 enrollment, 5 reconcile, all 35 non-shim lifecycle RPCs) enqueue
  their evidence in the mutation's transaction and commit or roll back with
  it. Newly adopted BFF/operator/CP surfaces include users/tokens, networks,
  VMs/volumes/imports/exports, snapshots, nodes (including enroll and
  revoke-certificate), monitoring-agent claim/revoke/rotate/reset, auth
  change-password/logout, images, VM/cloud-init templates, quotas, hypervisor
  settings, alert rules/alerts/notification test, all architecture mutations
  (create/update/archive/validate/check-fleet/import-yaml/plan/destroy-plan/
  discard-plan/apply/destroy/drift), NetBox config/dry-run/export/retry, and
  `/admin/volumes/:id/lease/force-release`, `/admin/migrations/:id/cancel`,
  `/internal/bootstrap-token`, and legacy `/api/v1/auth/logout`. Alert rule
  update/delete fold active-incident retirement and notification outbox writes
  into the same transaction; monitoring-agent claim sets explicit resource
  `monitoring_agent`/`vm_id` and pre-stamps `success`/201 on the ticket before
  enqueue; `/v1/networks/mutate` sets `network`/`network_id`; node
  revoke-certificate (`POST /v1/nodes/revoke-certificate`) sets
  `node`/`node_id`. The middleware still patches
  pending rows for non-deterministic final status/outcome mismatches and logs
  if dispatch already won the race. `MigrateVm` `Pending` replay uses the
  atomic guarded accept-plus-enqueue transaction (rollback on enqueue failure,
  pending row survives crash); a pure already-`Accepted` replay writes no
  state and records one direct row. `EnrollNode` validates and consumes its
  one-time bootstrap token, upserts node/inventory/version, performs optional
  VTEP/fabric registration, and enqueues evidence in one `BEGIN IMMEDIATE`
  transaction (certificate minting and per-node credential preparation still
  precede the transaction as a disclosed residual). The interceptor-denial
  writer drains every queued event losslessly on clean shutdown instead of
  capping at 64, logs the drained
  count, rejects shutdown-racing denials as `cause="closed"`, and still bounds
  the hard-kill/aborted-5s-drain residual. Direct inserts remain only for
  denials/failed-before-commit requests, read-shaped POSTs, no-op/idempotent
  branches, hard backup fences (501), install stubs, unknown-path 404
  fallbacks, the three `Unimplemented` lifecycle shims, and the
  `ResolveInspectRequiredOperation` relay; `/monitoring/v1/*` and excluded
  read-only/machine gRPC services are outside the operator audit surface.
  Multi-commit residuals (pre-transaction filesystem work, best-effort
  auxiliary `events` journal rows, architecture apply/destroy later
  plan/topology/operation commits) are documented in
  [audit-log.md](docs/specs/component/audit-log.md) and the
  [audit-outbox runbook](docs/runbooks/audit-outbox.md). Crash-injection,
  replay, rollback, refusal, resource/action, and status-pre-stamp tests cover
  each slice; no schema migration was required.

### Added
- **Core-managed standalone volume reclamation (#1080).** Deleting a detached,
  leased-clean standalone `volume_kind = 'data'` volume now works on
  core-managed nodes through a Core-journaled `DeleteVolume` operation
  (operation kind/subject added to the Core store by additive migration 0008)
  instead of failing closed at accept/dispatch. This is **delete-only**:
  standalone `volume create` remains refused on core-managed nodes, and
  VM-delete still detaches and retains disks by default (no implicit volume
  deletion). The BFF guard chain is unchanged (ownership, `data`-only kind,
  attached/in-flight/schedule guards, idempotent replay); the control-plane
  dispatch now additionally requires durable `owner_id` + `volume_kind` data
  provenance, checks the live NFS lease gate and fresh NFS facts, backfills the
  agent generation, and routes the delete to the owning node. The node runtime
  re-validates provenance/class/NFS identity and fails closed on **any**
  durable attachment (including stopped-VM attachments), cached volume handle,
  in-memory VM side-effect ownership, pending/unreleased NFS lease authority,
  or live local open; the NFS lease is released with
  `reason=volume_delete` and must be confirmed absent before destroy. The
  runtime also requires a positive caller `expected_generation` to equal this
  node's authoritative last-observed volume generation, checked before any
  close/lease/destroy side effect; observations are seeded monotonically
  through the targeted, node-bound `ObserveVolumeGeneration` backfill (legacy
  mode seeds both cache maps for parity), fail closed when absent, and are
  cleared on a node identity switch. Attach/detach Core commands lock both
  their VM and backing-volume subjects, with canonical sorted/deduplicated
  multi-subject lock sets so same-volume delete serializes and cannot
  deadlock. Stord's session-checked destroy returns typed `VOLUME_IN_USE`
  instead of `InvalidArgument`, rejects paths outside the configured allowlist
  including symlink escapes, and keeps missing local/LVM artifacts idempotent
  (iscsi/ceph still refuse loudly). Successful terminal delete converges the
  volume observed row to `Deleted` at the delete generation, removes
  per-source attachment observations and legacy observed fallback fields, and
  retains the `volumes`/`volume_desired_state` tombstone rows. **High-risk data
  deletion disclosure:** the target backing file or LV is irreversibly
  reclaimed on the node; rollback of the binary/schema is roll-forward only
  because earlier binaries cannot read the 0008 schema, so a true rollback
  requires restoring a pre-0008 control-plane DB backup and already-reclaimed
  artifacts remain gone. Legacy NULL-owner or NULL/non-`data`-kind volume
  deletion fails closed at dispatch (legacy/admin fixtures must seed
  provenance). Targeted coverage: migration 0008 rowid-order/index/CHECK and
  DeleteVolume accept/claim/reopen store tests; Core command
  provenance/class/NFS/generation validation and canonical lock-subject tests;
  executor attach-vs-delete/detach-vs-delete lock-overlap serialization tests;
  legacy adapter normalization/refusal tests; projection volume-forget tests;
  agent-core destroy ordering/lease/strict-validation plus generation
  observation targeting/monotonic/node-bound/legacy-parity tests; core-routed
  journal replay/status/refusal tests; runtime local/LVM/NFS/any-attachment and
  generation match/mismatch/zero/unobserved tests; orchestrator
  provenance/tombstone-generation dispatch recheck/lease/NFS/backfill/
  in-progress replay/terminal failure/dispatch-error tests; stord
  session/idempotency/allowlist/symlink/`VOLUME_IN_USE` tests; and BFF
  core-managed accept/journal route tests.

### Deprecated

- **Legacy lifecycle authority mode is deprecated and frozen (#1050).**
  `authority_mode = "legacy"` is a single-host compatibility path only and is
  targeted for retirement at the existing maintainer gate (**2027-06-30**) in
  [ADR-050](docs/specs/adr/050-retire-legacy-authority.md); no removal is
  claimed. `load_agent_config` now enforces
  `AgentConfig::validate_authority_mode_features()` before secret
  materialization/startup side effects: `legacy` with any cluster-1.0 gate
  (`cluster.enabled`, `migration.live.enabled`, `storage.nfs.enabled`,
  `network.vlan.enabled`, `ha.enabled`, `backup.enabled`) or
  `deployment.topology = "multi-host"` fails closed with a typed
  `ConfigError::Invalid` naming each offending key and the `core-managed`
  remediation. Single-host legacy configs with those gates off still load;
  shipped configs and the loader default remain `core-managed`. The
  legacy-only call-path inventory and parity-gap checklist (standalone volume
  create, volume restore/delete-snapshot, VM snapshot restore, live migration
  and control-plane-driven re-homing, executor `UpdateVm`/network attach-detach,
  remaining legacy gRPC effectors, and legacy copy replay/supervised lane) are
  in
  [docs/specs/ops/legacy-authority-retirement.md](docs/specs/ops/legacy-authority-retirement.md);
  the current go/no-go verdict is **NO-GO** and legacy code/`AgentAuthorityMode`
  are not removed in this change. The mode matrix, startup-authority, legacy
  adapter, executor, architecture, and operations docs now state the fence and
  the drain/re-home limitation truthfully. No proto or schema change; no data
  migration. Targeted tests cover every fenced gate, the combined error,
  single-host legacy acceptance, and unaffected core-managed/core-native
  acceptance.

### Fixed

- **Qualification harness: default deployment and failed-run trees moved out
  of `/tmp`.** `deploy.sh` now creates its default test dir atomically under
  the validated root-owned `${CHV_QUAL_ROOT}/deployments` tree and preserves
  failed-run post-mortem trees there instead of `/tmp/chv-qual-failed-*`;
  `nightly-run.sh` discovers and preserves failed trees only in that root-owned
  location. This fixes the nightly m4.7 abort where the `nwd-state-before`
  baseline's strict ancestor check rejected `/tmp` (mode 1777) before the
  scenario ran. The firmware `/tmp` staging exception is unchanged. Harness
  only; no qualification is claimed.
- **A stord restart during a disk migration fails fast and cleans up owned partial destination volumes (#1057).** Source and destination migration state is now durably journaled under the stord runtime directory (`<runtime_dir>/migrations/`) with atomic short target-independent temp-sibling + `sync_all` + rename + directory sync writes and an explicit schema version. The journal directory must be a real directory (symlink/non-directory refused) and its `0700` mode is enforced (setup failure is fatal); journal ids are validated against the actual record filename length before any pre-stat/journal/artifact filesystem side effect (and mapped to `invalid_argument` at the gRPC boundary), so oversize ids are clean validation errors rather than `ENAMETOOLONG` I/O. Each source checkpoint records role, peer, volume, phase, dirty-round/bitmap progress, bytes, digest, and a monotonically increasing generation; on startup, an active pre-restart source task is rehydrated as terminal `Failed` with a restart explanation and `needs_vm_pause = false`, so a status poll from the agent resumes the paused source VM without waiting for the control-plane reaper. Terminal source records are rehydrated as-is for post-restart status and retained rather than auto-pruned (a disclosed journal-growth residual). Destination records prove ownership before creation (`Preparing`/`Receiving`/`Finalized`/`Retained`): restart recovery destroys a provably stord-created partial volume and retires its record idempotently only after validating that a local-class locator is exactly `{volume_id}.img`, canonically contained under `runtime_dir`, and a regular file if present (absolute/`..`/unexpected/symlink-escaping locators fail closed before `destroy`); it preserves a verified `Finalized` volume (with the record removed only after the verified `FinalizeAck` is queued, so a crash either side leaves the committed volume and either clears a leftover record or finds none), never touches a pre-existing carrier, and preserves an explicitly `Retained` verification/protocol-failure partial for operator inspection. Explicit rejection retention is ordered before the rejection response: `Retained` is persisted (or the stale active record removed) before `Ack{ACK_CRC_MISMATCH}` or `FinalizeAck{verified:false}` is sent (out-of-bounds persists/removes before the stream fails, with no Ack), so a crash right after the peer observes a rejection cannot cause restart recovery to delete the retained partial. If persisting `Retained` fails, the receiver retries and then removes the stale `Receiving` record as a fail-closed fallback so restart will not destroy the retained partial, surfaces a severe outcome without claiming retention was persisted, and explicitly warns if that removal also fails. An ambiguous pre-create intent, a create-failure race with an externally appeared artifact, an invalid local locator, or a backend that refuses `destroy` (Ceph/iSCSI) fails closed loudly with the journal record retained for operator cleanup. If persisting the ambiguous `preexisting_artifact = None` downgrade after a create failure fails, the stale destructive `Preparing(Some(false))` record is removed (or quarantined out of the `*.json` recovery set as a `.migration-quarantine-*.stale` stray if removal fails) and a severe error is surfaced; if neutralization also fails, the operation fails closed with `DESTINATION_CREATE_FAILURE_JOURNAL_UNSAFE` rather than continuing the ordinary create-failure path. Only regular `*.json` journal entries are considered: `.tmp` siblings, non-`.json` files, and non-UTF-8 filenames are ignored as strays; a `*.json` entry that is symlink/non-regular, corrupt, misnamed, or unsupported-version fails startup instead of silently dropping ownership; a missing journal directory is the normal empty state. Journal write/removal failures are surfaced rather than silent: a failed initial trigger checkpoint refuses the migration (and a failed cleanup removal of that initial record is logged at error level rather than discarded), a failed sender checkpoint fails it, a failed `Receiving`/`Finalized` persist aborts/cleans up before readiness/ack, a failed terminal source-failure write leaves the last durable active checkpoint for restart recovery to convert to `Failed`, and failed cleanup removals are logged and retried idempotently on restart. Transport/premature stream aborts now destroy the stord-owned partial destination volume (explicit CRC/out-of-bounds/digest rejections keep the existing retained-partial contract with the retention-persistence fallback above), and local create failures remove their own half-created carrier. This is fast-fail plus cleanup, not stream/bitmap resumption: a retried migration is a fresh full transfer. The detached-local snapshot/clone/restore/delete lifecycle is pinned by a restart test; non-local or unknown snapshot classes keep the #376 cross-restart caveat.
- **Boot-liveness waits 60 s by default and is operator-configurable (#1064).**
  The #1032 gate kept a fixed 15 s window; the nested-KVM lab observed a
  legitimate Ubuntu noble UEFI boot print its kernel banner at ~15.1 s, so a
  create whose guest did execute was falsely reported `BOOT_DID_NOT_EXECUTE`.
  The production default is now 60 s, and the agent's top-level
  `boot_liveness_timeout_secs` overrides it (absent ⇒ 60; accepted range
  `1..=120`, with `0` and larger values rejected as invalid config at startup
  rather than silently clamped). The legacy start/reboot RPCs await the gate
  synchronously, so their dispatch deadline is 150 s, above the maximum
  window; the adapter's deadline uses `checked_add` and returns a typed
  `InvalidArgument` rather than panicking on an unrepresentable test-seam
  duration. The pending generation is recorded before the first console poll,
  so a caller cancelled by a control-plane deadline leaves the already-running
  retry something to re-probe instead of returning idempotent success. Both
  agent adapter constructions wire the configured value. The gate remains
  fail-closed: a timeout still returns the typed `BOOT_DID_NOT_EXECUTE` and
  retains the VMM and its attached storage.
- **The agent stops churning on permanently undeliverable reports (#1065).**
  The direct report path now applies the same classification as the shared
  pending-queue drain: a deterministic refusal (`NOT_FOUND` for a VM the
  control plane no longer knows, `INVALID_ARGUMENT`, ...) drops the message
  with the existing bounded warning instead of treating it as a connectivity
  failure. The telemetry client is kept, no connectivity failure is recorded,
  no "control plane contact lost"/"restored" transition is emitted, and the
  message is not re-enqueued. Transient errors (`UNAVAILABLE`,
  `DEADLINE_EXCEEDED`, ...) still defer, record a failure, and retry.
  **Residual resolved by #1070:** the stale agent-side VM fragment is retired
  at startup and its runtime directory quarantined; the repeated warning is
  downgraded after the first occurrence. See the #1070 entry below.
- **Stale agent VM fragments are retired and quarantined at startup (#1070).**
  When the Core authority definitively does not know a cached VM fragment and
  has no `accepted`/`running` operation for it, startup removes the fragment
  from the reported projection, records a bounded `retired_vm_fragments`
  audit entry (64 entries, oldest dropped), and moves an existing runtime
  directory by rename into
  `/var/lib/chv/agent/orphaned-vms/<vm_id>-<unix_ms>/` (the `orphaned-vms/`
  root is mode `0700`; the moved directory keeps the runtime directory's mode;
  never auto-deleted). `orphaned-vms` is a same-filesystem sibling of `vms/`,
  outside the VM-id namespace, so no VM id can collide with it — including
  `.orphaned`, which is a valid id and is quarantined like any other. The `/proc` VMM scan
  must prove no live owner; `Found` or `Unreadable` refuses the batch and
  changes nothing. Quarantine is part of the fail-closed decision: a skip (for
  example a directory newer than the agent start) or a rename error refuses the
  whole batch, retires nothing, and saves nothing, so an orphan can never be
  dropped from the cache while its directory stays live; moves already made in
  that batch are rolled back. Repeated permanent-drop warnings are now WARN once
  per `(kind, error_code, subject)` and DEBUG thereafter, cleared on acceptance
  or when the subject leaves the cache.
- **Agent-only nodes no longer pull in or restart-loop the control plane
  (#1066).** `chv-agent.service` keeps
  `After=chv-controlplane.service` for ordering but now `Wants=` only
  `chv-stord.service` and `chv-nwd.service`; the single-host installer already
  enables and starts the control plane itself. The packaged and example
  `chv-controlplane.service` units also carry
  `ConditionPathExists=/etc/chv/controlplane.toml`, so an explicit start on a
  role-installed agent-only host without that config is skipped as
  inactive/dead rather than failed, and `Restart=on-failure` does not loop it.
  The condition is defense in depth, not the primary guard: the
  `chv-controlplane` package ships the config as `config|noreplace`, so a host
  with every package installed can satisfy it. Removing the agent's `Wants=`
  is what keeps that control plane stopped. Packaging tests pin the agent's
  ordering/wants, the condition in both unit copies, and byte-identical
  packaged/example control-plane units; the upgrade guide is role-specific.
  The three-node lab verified the no-config, config-present, and
  control-plane-host shapes, including `NRestarts=0`.
- **The default NoCloud seed no longer fails cloud-init schema validation
  (#1071).** The built-in `user-data` used to include
  `ssh_authorized_keys: []`; cloud-init requires `minItems: 1` for that key, so
  the whole document was rejected with
  `users.0.ssh_authorized_keys: [] is too short`. The key is now omitted, which
  has the same meaning (the `ubuntu` user has no authorized keys) without the
  schema failure. Caller-supplied `user-data` is still written byte-for-byte;
  only the `None` path uses the built-in default. Unit tests pin the default's
  YAML shape, omission of empty key lists, and caller-byte preservation. In
  the partial lab lane a normal-path guest reached cloud-init completion and a
  login prompt with no `schema.py`, schema-validation, or
  `ssh_authorized_keys` console output.
- **Tarball installs no longer shadow package-owned systemd units (#1078).**
  `scripts/install.sh` and `scripts/quick-install.sh` now install the four
  canonical `chv-*.service` units into the vendor directory
  (`/usr/lib/systemd/system`), matching the packages, instead of
  `/etc/systemd/system`, whose higher precedence previously kept stale tarball
  units active across package upgrades. Tarball-owned copies are staged under
  `/usr/local/share/chv/systemd`. A shared shell helper removes a legacy
  `/etc/systemd/system` unit only when its SHA-256 exactly matches the frozen
  allowlist of unit bodies CHV is known to have shipped; an
  operator-modified unit, symlink, or package-owned path is preserved with a
  warning. Package postinstall invokes the same cleanup, and package
  postremove restores a staged tarball unit only into an absent vendor path,
  so tarball/package transitions do not overwrite each other's files. The
  regression suite covers historical unit bodies, tarball-to-package and
  package-to-tarball transitions, postinstall cleanup, fallbacks, and paths
  with spaces. This is an install/upgrade fix, not a qualification claim.
- **An explicit VM stop now terminates and reaps the VMM (#1079).** Previously
  `StopVm` could report `Stopped` while the `cloud-hypervisor --no-shutdown`
  process was still alive, and the next start depended on a manual kill. An
  explicit stop now presses the ACPI power button, waits the bounded graceful
  window, removes the runtime entry, asks Cloud Hypervisor for an orderly
  `vmm.shutdown`, verifies process death, and falls back to an
  identity-checked `SIGKILL`; owned children are reaped, adopted PIDs must be
  proven gone, and the runtime entry stays removed.
  The teardown is cancellation-safe: a guard keeps ownership and the
  per-VM lifecycle lock until death is proven, restores the entry if the kill
  is refused or ineffective, and otherwise finishes console/relay cleanup
  even if the RPC future is cancelled. Explicit stop rotates
  `console.log` to `console.log.last`, stops the vsock relay, and a later
  start re-derives the VM and spawns a fresh VMM from the persisted payload.
  A repeated stop is idempotent only when the on-disk VM config exists and a
  completed `/proc` scan proves no live VMM owns the API socket; a live
  untracked VMM or an unreadable scan fails closed instead of reporting
  `Stopped`. Guest-initiated shutdown is unchanged: the VMM remains under
  `--no-shutdown` and the next start boots it in place. Tests cover graceful
  shutdown, kill fallback and refusal, adopted-VMM reaping, cancellation after
  runtime-map removal, console rotation, idempotent retry, and
  start-after-stop; the qualification harness now asserts process absence
  after explicit stop.
- **Cross-node volume attach/detach now follows VM placement or refuses before
  any write (#1081).** The accept path resolves the VM's authoritative node
  through `COALESCE(vm_desired_state.target_node_id, vms.node_id)` and treats
  only the exact `nfs` storage class as shareable. A node-local or unknown
  class offered to a VM on another node is refused synchronously with HTTP
  409 / `VOLUME_NODE_MISMATCH`, naming both nodes, before an operation or
  optimistic attachment is written; the old behavior accepted it and failed
  later at dispatch. A cross-node `nfs` attach persists the VM's node as the
  operation's durable `dispatch_node_id`, so the attachment is dispatched to
  the node that runs the VM, and a dispatch-time recheck terminalizes the
  operation before any agent RPC if placement changed after accept. The
  `migratable` data-format hint does not make a local volume shareable.
  Detach uses the recorded VM node, including the physical `vms` row retained
  after a delete tombstone, so a cross-node NFS attachment can still be
  released; a non-shareable cross-node detach is refused and an unknown VM
  node fails closed. Unknown VM placement on attach keeps the pre-existing
  fail-open compatibility behavior, while same-node attach/detach keeps
  claim-time dispatch resolution. BFF, lifecycle, store, and orchestrator
  tests cover the typed body, no-write refusals, class/placement decisions,
  durable dispatch, tombstone detach, and stale-placement rechecks.
- **Firmware boot rejects raw images without an EFI system partition (#1032).**
  Before creating the VMM or its API socket, the agent inspects the declared
  boot disks' partition tables; the transient runtime dir and prepared
  volume/NIC sessions are unwound if it refuses. A create is refused with the
  typed `BOOT_ARTIFACT_MISSING_ESP` code only when every attached disk yields
  a definitive verdict and none exposes an ESP; a direct ext4 image is
  definitive no-ESP evidence. An ESP on any disk wins over another disk's
  probe error; with no ESP, an unreadable or malformed image fails with
  `BOOT_ARTIFACT_PROBE_FAILED`. If any disk is indeterminate (qcow2,
  partitionless/FAT-superfloppy, declared non-raw, or a GPT FAT-bootable
  partition), the create is accepted with a warning that bootability was not
  proven, even if another disk has no ESP. The parser also accepts a 4Kn GPT
  header at byte 4096, including a full 4096-byte header (not KVM-qualified),
  and detects a FAT superfloppy from its BPB before reading an MBR partition
  table. The legacy authority records the exact code in the runtime
  `last_error` (so the control plane's `operations.error_code` is exact) and
  keeps a `"{code}: {display}"` prefix in its direct-create status text; those
  are text, not a structured field.
- **The agent retries enrollment instead of requiring a restart (#1035).**
  Startup uses bounded backoff and network deadlines, and the first control-plane
  connection retries a pending enrollment; the qual deploy now waits for the
  control-plane gRPC listener on `127.0.0.1:8443` before starting the agent.
- **A create with desired power state `Running` boots the guest before the
  operation can report success (#1036).** Both authority paths send `vm.boot`
  after creating the VMM; `Stopped` creates still never boot. Core boots
  through the lease-fence-checked helper and, on a boot-attempt failure,
  returns the typed `BOOT_DID_NOT_EXECUTE` while deliberately retaining the VMM
  and the prepared volume/NIC side effects for a later delete (a pre-boot
  console-barrier failure instead returns retryable
  `RuntimeFailure::RuntimeUnavailable` and issues no boot). The legacy direct path
  compensates only when the compensating delete is proven; if the delete
  fails it retains the prepared storage/NIC ownership and logs both errors.
  Legacy reconcile create/recovery/re-create record the exact
  `BOOT_DID_NOT_EXECUTE` code so the control plane's correction path keeps the
  boot volume attached instead of releasing it as never materialised.
  Mixed-version control-plane/agent pairs are unsupported; the upgrade guide
  requires stopping all services and restarting the same build
  control-plane-first.
- **The all-in-one tarball install refreshes `chvctl`, and the fresh-host leg
  reads its own evidence copy (#1037, #1038).** The all-in-one
  `install_binaries_and_assets()` path installs
  `${EXTRACT_DIR}/bin/chvctl` alongside the four daemons, so an upgrade
  replaces the stale CLI (older tarballs without it warn and leave the
  existing binary untouched). `check_binaries_version()` now asserts
  `chvctl`'s candidate commit through its `version` subcommand. The fresh-host
  `run_boot_leg` reads the copied `${leg}-results.txt` for the FAIL listing,
  `LEG_RC`, and tail, and validates the copy, instead of grepping a transcript
  that was deleted for passing legs.
- **A start no longer reports `Running` without observing guest execution
  (#1032).** After a fresh boot — create's first boot, a normal start, a
  reboot, and a VMM respawn — the agent now waits up to the configured
  boot-liveness window (60 s by default) for a Linux
  kernel banner (`Linux version`) at or after an ordered boot watermark on the
  serial console. Console data is generation-tagged: every fresh boot advances
  a shared generation and flushes the writer, which drops any message whose
  producer generation is stale *before* the watermark is sampled. A producer
  (broadcaster) captures its generation once, when it starts, so a read already
  in flight when the generation advanced — or any later read by that retired
  producer — cannot satisfy the new boot; a retired producer stands down
  instead of reconnecting. A VMM re-spawn retires and replaces the
  broadcaster; a reboot forces the old read to EOF only after the VMM tears
  down the peer, and a new-generation broadcaster then takes over. A failed
  reboot does not restore the retired generation/handle (the producer may
  already have exited): the still-running VMM gets a fresh generation, an
  ordered flush, and a replacement broadcaster, so capture survives without
  another lifecycle call. Pinned Cloud Hypervisor v53 re-creates the console
  device on `vm.reboot`, so a Pty reboot re-opens the new
  `/config/serial/file` that `vm.info` reports and starts the replacement
  reader on it; the old pty's output is ignored. A successful reboot whose
  replacement endpoint cannot be opened returns the retryable
  `BACKEND_UNAVAILABLE` (an observation gap), never
  `BOOT_DID_NOT_EXECUTE`. A retry through `start_vm` on that still-running VM
  re-opens the pty from the CURRENT `vm.info` — never the stale pre-reboot
  slave — and fails retryably if no producer survives instead of reporting
  idempotent success. A failed reboot whose rollback flush also fails leaves
  the generation usable for that retry rather than permanently retired. The
  producer lifecycle is explicit (`Starting`, `Draining`, `Reconnecting`,
  `Exited`), not an alive flag. `Draining` is published by the reader itself,
  immediately before its first read, so a cycle still queued behind the
  blocking pool is not established capture; the reader also publishes the
  endpoint-loss state (or the Pty terminal state) before it returns, so a
  retry can never observe a stale `Draining` over a lost endpoint. A retry
  that arrives during a Socket reconnect waits for that attempt, a producer
  that exits before the acknowledgement is never reported as established, and
  a superseded producer cannot publish over its replacement. The barrier fails
  closed: if the writer does not
  acknowledge within 2 s (or its channel is closed), no `vm.boot`/`vm.reboot`
  is issued; the start/reboot/create-boot returns the retryable
  `BACKEND_UNAVAILABLE`
  (`RuntimeFailure::RuntimeUnavailable`) and the VMM/storage are retained,
  instead of recording a healthy or terminal boot failure. Timeout of the banner wait still fails with the typed
  `BOOT_DID_NOT_EXECUTE` code (`FAILED_PRECONDITION`; Core
  `RuntimeFailure::BootDidNotExecute`). A non-2xx reboot is only accepted when
  `vm.info` proves the VM is Running/Paused. Serial modes `Off`/`Null` have no
  console endpoint and are a documented unverified-liveness exemption: the
  boot is not failed for lack of a banner, a one-time warning is logged, and
  observed health is never promoted to `Healthy` (a fresh VM stays `Unknown`).
  Only an `Observed` boot may set `Healthy` or clear failure bookkeeping.
  `AlreadyRunning` keeps its idempotent runtime-status success but preserves
  `health_status`, `last_error`, and failures, so an adopted `Unknown` VM and a
  previously `Unhealthy` VM are not laundered into health. Every explicit
  start/reboot failure records `Unhealthy` with its stable code; runtime status
  follows `vm.info` when available (a paused VM stays `Paused`); `resume` and
  the migration completion hook (`mark_running`) change only runtime status and
  preserve the source health/error/failure state. Legacy observed health
  reports `Running`/`Unhealthy` with the exact code, while Core observed health
  remains `Unknown`. An already-running VM keeps idempotent success unless a
  previous start of the same VMM generation timed out, in which case one
  non-blocking re-probe runs over a fixed console range and bounded byte
  budget. The boot-liveness window is a liveness gate, not a boot SLO or
  userspace-readiness check, and this is not a production/KVM qualification
  claim.

### Known issues

- **The #1032 gate proves a kernel banner, not userspace readiness.** A VM may
  be reported `Healthy` after a successful start while cloud-init, networking,
  or sshd are still failing. Verify in-guest health separately; the gate does
  not replace guest-level monitoring. Serial modes `Off`/`Null` cannot supply
  the banner at all: boots succeed as unverified liveness and observed health
  stays `Unknown`, so those workloads need in-band monitoring.
- **The console generation barrier is bounded, not instantaneous (#1032).**
  The writer has 2 s to acknowledge the ordered barrier. A writer that is
  wedged longer than that fails the start/reboot/re-spawn closed (retryable
  `BACKEND_UNAVAILABLE`, no boot issued, VMM/storage retained); it is not
  retried automatically. A reboot that succeeded but whose replacement console
  endpoint cannot be opened is a retryable observation gap, not evidence that
  the guest failed to boot; health is not promoted. Retrying `start_vm`
  refreshes the endpoint from the current `vm.info` and fails retryably if no
  broadcaster survives, so capture is never silently reported healthy over the
  stale pre-reboot pty. The banner heuristic
  (`Linux version` on the serial console) still proves only that a kernel
  started, and the retirement/flush/pty-reopen behavior has been exercised
  with fake processes, files, and mock adapters — not on real KVM or with
  headless/`nokaslr`-restricted guest configurations.
  Production/KVM qualification remains outstanding.

## [0.4.0-rc.19] - 2026-12-14

> Cumulative from `v0.4.0-rc.18` (`77017121`, 2026-12-12); 207 commits.
> rc.19 replaces the superseded rc.18 as the stable-base candidate. It is a
> pre-release: no qualification is claimed. The exact-tag real-KVM lane has
> not run; fresh-host 4/4 passed locally at the tag (not a GitHub Actions
> run); the Stage C window opened with the clean install on 2026-12-14 and
> day 1 is recorded in `docs/release/current-status.md` and
> `docs/evidence/production-readiness/v0.4.0-rc19/`.

### Added
- **Core-managed `nfs` attach/detach (#869).** In `core-managed` authority
  mode the CP attach/detach carriers now become journaled `AttachVolume`/
  `DetachVolume` mutations instead of inline runtime calls: the authority
  builds the next topology, the store reconciles `attachments`, and the
  runtime acquires the write lease before the stord open, hot-plugs via
  `vm.add-disk`, removes the device before detach/close, and persists the
  hot-plug into `vm-config.json` so a VMM respawn replays it. The legacy path
  is unchanged; force-detach under Core mode is refused.
- **Operator force-release for a stuck volume lease (#869).** Admins can clear
  a `suspect`/`fenced` row through `POST
  /admin/volumes/:id/lease/force-release` or `chvctl volume
  force-release-lease`. The observed holder + epoch and a non-empty reason are
  required, the reason is stored as `operator-force-release: …`, and a healthy
  `held` row is refused.
- **`nfs` is selectable in the WebUI volume-create form**, matching the shared
  backend-class vocabulary; `chvctl volume`/`vm` help text lists it.
- **Audited operator reclaim for a retained re-dispatched clone target
  (#990).** A `CloneVolume` that failed after a re-dispatch keeps its target
  row because the carrier may already be published. Admins can now run
  `chvctl volume force-reclaim-clone-target <volume-id> --confirm` (or `POST
  /v1/volumes/reclaim-clone-target`) to have the owning node perform a
  read-only artifact probe and, only when no carrier and no in-flight `.part`
  is observed, delete the retained target and journal a `ReclaimCloneTarget`
  audit operation in one transaction. A probe transport failure is retryable
  and removes nothing; the probe is point-in-time, so a later clone retry can
  still race the freed id.

### Fixed
- **Firmware boot now uses the Cloud Hypervisor edk2 UEFI firmware (#1002).**
  The installer pinned rust-hypervisor-firmware 0.5.0, which on the lab host
  let `CreateVm` report success and `power_state` `Running` while the guest
  never executed (0-byte console). `scripts/install.sh` now downloads the
  pinned `cloud-hypervisor/edk2` build `ch-97eeb7b09` (`CLOUDHV.fd` on x86_64,
  `CLOUDHV_EFI.fd` on aarch64), verifies its SHA-256 and expected size before
  installing to `/var/lib/chv/hypervisor-fw`, and fails closed on a mismatch.
  The installer is upgrade-safe: it re-verifies an existing firmware file,
  keeps a match that already has `chv:chv` `0644` (a wrongly-owned/moded match
  is reinstalled rather than normalised by pathname), and atomically replaces a
  mismatch (including the legacy 134536-byte artifact) with the verified
  download through an exclusive descriptor whose size/digest are checked on the
  open inode; the `chv`-writable destination pathname is never reopened for
  content. It aborts rather than keeping an unknown firmware if that download
  cannot be verified. The
  package postinstall warns when the file is missing or is the legacy
  artifact; it never fails the package install.
  `scripts/quick-install.sh` provisions the same pin through the same
  size/digest/upgrade contract (x86_64; it warns and skips on other arches),
  and the real-KVM `env-preflight.sh` now verifies and installs the same
  artifact instead of overwriting it with the legacy 0.5.0 file. The harness
  opens and reads the chv-writable cache in a timeout-bounded child that
  checks the opened descriptor type (so a racing symlink-to-FIFO cannot block
  root), verifies the exact size/digest in a root-only temp, and stages the
  verified firmware into a dedicated root-only `mktemp -d
  /tmp/chv-qual-fw.*` directory before configuring the VMM, so firmware
  staging no longer depends on the ownership or symlink state of a
  caller-supplied test directory. On a cache mismatch the temp is truncated in
  place, never unlinked, so the pinned-download fallback reuses the same 0600
  root-owned inode instead of recreating the randomized path under root's
  umask. `--skip-cleanup` preserves that stage directory because the live
  stack's `firmware_path` points at it. This does
  not make the rest of the qualification tree a trust boundary: candidate
  daemons are still staged under the chv-writable qual tree and executed as
  root, and the guest-image `.part` path is unchanged. Deferred to #1033
  (qualification tree is chv-writable while root stages/executes artifacts).
  Firmware-boot images now need an EFI system partition and bootloader;
  BIOS-only images require explicit direct-kernel boot, with no silent
  fallback.
  The boot-liveness guard from #1002 — do not report `Running` when the guest
  never executes, and surface a typed boot failure — is **not** part of this
  change; it is tracked in #1032.
- **The audited clone-target reclaim works through the shipped `chv-stord`
  backend shape (#1014).** `chv-stord` erases the selected backend to
  `Box<dyn StorageBackend>`, and the blanket forwarding impl did not forward
  `stat_artifact`/`supports_artifact_stat`. Every local-class probe was refused
  as an unsupported class, so `chvctl volume force-reclaim-clone-target …
  --confirm` returned `500` and the #990 repair path was unusable in a real
  deployment. Both methods now forward, and the empty class (a local alias)
  takes the same path-allowlist gate as the named aliases. A boxed-shape
  `StatVolume` test pins both the clean-absence result and the empty-class
  allowlist refusal.
- **Detached volumes can be restored and have snapshots deleted without a
  session (#1003).** stord's `restore_snapshot`/`delete_snapshot` now use the
  same detached-local fallback as `prepare_snapshot`/`prepare_clone`, so a
  standalone local volume needs no live session; the detached handle still
  only resolves the existing regular `{volume_id}.img` under the runtime dir
  through the same path-allowlist and symlink gates as `open`. All four verbs
  now refuse a non-`local` class that the backend still knows (for example
  `nfs` on the local file backend's class registry) with the typed
  `SNAPSHOT_UNSUPPORTED_BACKEND` naming the class, and a backend that cannot
  serve a detached carrier is named instead; neither is `NOT_FOUND
  {resource: "session"}` any more. The legacy `local-file`/`localdisk`
  aliases keep the local carrier lifecycle. A same-id runtime-dir file is
  never used for a known non-`local` class, and a genuinely absent local
  carrier keeps `NOT_FOUND` naming the volume artifact. The #967 gate is
  unchanged; after a restart the class registry is empty, so a not-yet-served
  detached volume takes the carrier-miss path.
- **`chvctl vm resize` accepts a single dimension (#1001).** The BFF parses
  `cpu_count`/`memory_bytes` (or `memory_mb`) as optional, validates only the
  supplied values before the transaction, and resolves an omitted dimension
  to the current `vm_desired_state` row inside the existing `BEGIN IMMEDIATE`
  (no pre-transaction read, no client-side fetch). The idempotency key and
  quota delta are derived from the resolved pair — an omitted dimension
  contributes a zero delta — the response `summary` names only the dimensions
  that actually changed, and a request with neither dimension is a 400.
- **An `nfs` volume that runs out of space now surfaces `degraded` health,
  not just a terminal error (#983).** The `NFS_CAPACITY_EXHAUSTED` refusal
  (create/open and mid-copy snapshot/clone/restore) also records a per-volume
  health observation, so `GetVolumeHealth` reports
  `degraded`/`NFS_CAPACITY_EXHAUSTED: …` for a sessionless volume instead of
  `unknown`. The observation reuses the refusal's own reason bytes, is
  bounded by a ten-minute TTL, is cleared by a successful open or live-session
  probe (and by destroy), and is lost on a stord restart; non-`nfs` classes
  keep their existing codes and record nothing.
- **Declared `qcow2` volumes are no longer materialised raw, and `AddDisk` can
  carry a declared format (#984, #985).** stord now reads `image_type` from the
  locator for every class: a declared `qcow2` with no file, or an existing
  non-qcow2 file, is an `INVALID_ARGUMENT` refusal instead of a sparse raw file
  that fails later at the Cloud Hypervisor open; `raw` keeps the existing
  sparse-create and qcow2-seed-conversion rules, and an absent declaration
  keeps autodetect byte-for-byte. The control plane emits the top-level
  `image_type` only for a non-`nfs` `qcow2` row, and `AddDiskRequest` gained an
  additive optional `image_type` field that the agent validates; the CP
  `AddDisk` dispatch surface remains unwired.
- **Legacy VM creates can no longer report false `Running`; a failed create
  releases its boot volume and a delete of a never-materialised VM converges
  (#1005).** A generation-1 legacy create whose declared boot capacity is
  smaller than the seed's materialized size (raw on-disk length or qcow2
  virtual size) is now refused on the agent dispatch — the API has already
  accepted the task — with an in-band `CreateVm Failed` / `INVALID_ARGUMENT`
  ack before the agent journals its fragment/cache, using the same shared
  sizing helper as the stord guard and only for volumes stord would actually
  seed (an existing artifact is left untouched). Legacy `DeleteVm` treats the
  agent's `vm not found` as idempotent success only when this node has local
  evidence it accepted the VM (a journaled fragment, runtime dir, or persisted
  tombstone), so a misrouted delete still surfaces; a refused create records a
  `create_refused` tombstone and every delete success records `deleted`, so a
  duplicate delete (lost ack) converges after the fragment is gone. The
  tombstone is only written while that dispatch is still current and no
  accepted fragment exists, so a preflight that lost the race to a newer create
  cannot resurrect cleared evidence; tombstones expire after seven days and the
  map is capped at 4096 (oldest evicted first, pruned on write and on load). A
  terminal `CreateVm` failure detaches only
  never-materialised boot volumes (`Pending` with no observed state) in the
  same transaction as the terminal write; observed or non-`Pending` volumes
  stay attached under the #792 retention contract.
- **Snapshot-family accepts are serialised per volume (#993/#996).** A second
  live `SnapshotVolume`/`RestoreVolume`/`DeleteVolumeSnapshot` accept now fails
  with 409/`ALREADY_EXISTS`; the in-flight marker records the accepting
  operation id and can only be cleared by that operation's terminal
  transition; a non-retryable terminal accept replay is a no-op that writes no
  marker state (while `Failed/INTENT_PERSISTENCE_FAILED` accepts remain
  retryable, are re-accepted only when the operation type, volume, and
  canonical `snapshot_name` match, and re-conflict until the live owner
  clears). Replaying a caller-supplied `meta.operation_id` (set by direct gRPC
  callers; the BFF/`chvctl` do not set it) with a different snapshot-family
  RPC, volume id, or canonical `snapshot_name` is refused with 409, naming the
  journaled operation type, volume, and recorded vs requested name, instead of
  redirecting the existing operation. The caller key is scoped to one RPC and
  resource for every operation type: replaying it through a different RPC or
  resource id is refused with 409 before any backfill, intent, marker, or
  accept write. A legacy NULL `correlation_id` row is
  backfilled and re-accepted only when the requested name matches the volume
  marker's recorded name for that operation (or no name is recorded); the
  marker write binds `snapshot_name` to the operation's recorded
  `correlation_id` in the same transaction, so the marker name can never
  diverge from `operations.correlation_id`. A mismatch refused by that atomic
  binding is non-terminalising: it cannot fail the shared operation or clear
  the live marker.
- **Buffered-I/O shared-storage preflight fails closed (#869).** An absent,
  non-UTF-8, or malformed applied disk fragment is refused
  (`MIGRATION_DISK_SPEC_UNRESOLVED`) instead of being treated as "all disks
  are direct".
- **`NFS_UID_MISMATCH` is now enforced (#869).** The placement gate compares
  each fresh eligible node's probe `uid`/`gid`; divergence is an access
  refusal (403 at the BFF) instead of an admitted mount. Nodes that report no
  numeric identity remain compatible.
- **Unmapped stord in-band codes now fail closed, while transient `IO_ERROR`
  stays retryable (#981).** The agent's snapshot/clone/restore/delete seam
  maps only `BACKEND_UNAVAILABLE` and `IO_ERROR` to the transport/retry class.
  Every other code is an in-band terminal `Failed` ack with its own typed code
  (`SNAPSHOT_UNSUPPORTED_BACKEND`, `SNAPSHOT_IN_USE`, `CLONE_CAPACITY`/
  `RESOURCE_EXHAUSTED`, `NOT_FOUND`, `INVALID_ARGUMENT`); an unrecognised code
  becomes `INVALID_ARGUMENT` carrying the raw stord code. A deterministic
  backend refusal can no longer re-dispatch without consuming the control
  plane's retry budget, and a transient LVM/Ceph spawn failure is no longer
  terminalised.
- **`nfs` attach validates the export block and refuses terminally (#1004).**
  The legacy attach path now requires the validated `nfs` block, rejects an
  empty or relative `nfs.mount_path` in the shared locator helpers, and
  refuses an `nfs` block on a non-`nfs` class before any lease or stord open.
  Spec-level attach problems are acked in-band
  `Failed`/`INVALID_ARGUMENT` and terminalised on the first dispatch instead
  of exhausting retries as `DISPATCH_FAILED`; transport, lease, and stord open
  failures keep their existing status and retry behaviour.

### Deferred

- **Never-materialised boot-volume rows are not reclaimed in rc.19 (#974).**
  The #1015 fix still releases a failed create's never-materialised boot
  volume (`Detached`, fresh generation), but rc.19 deliberately keeps the
  volume row. A `Pending` volume with no observation is not proof that the
  Core/stord side never materialised storage, so row reclamation needs a
  safe probe; tracked in #974 for post-rc.19.

## [0.4.0-rc.18] - 2026-12-12

> Cumulative from `v0.4.0-rc.17` (`f0a505bd`, 2026-12-08). rc.17 was
> published without a dedicated CHANGELOG heading, so a few entries below
> shipped in rc.17 as well; everything from the cluster-1.0 wave landed after
> it. No qualification is claimed by this section — rc.18's Stage C window
> opens with its first clean install.

### Security
- **Enrollment bootstrap identities now name their node (#895).** `EnrollNode`
  binds the inventory's asserted `node_id` to the mTLS peer certificate, but
  the installers still minted the enrollment client certificate with a shared
  `CN=chv-agent` (and the KVM qualification harness with `CN=qual-enroll`).
  Every fresh install and the nightly enrollment prelude therefore failed
  closed with `peer node_id ... does not match request node_id ...`. The
  installers now resolve and persist the node id before minting, reuse an
  existing recorded id on reinstall/upgrade, and mint
  `CN=<node_id>`/`SAN=DNS:<node_id>` (replacing a legacy `CN=chv-agent` pair).
  The qualification harness mints the same identity and waits for the issued
  client certificate through `agent-cache.json` under
  `identity/<generation>/` instead of the removed flat `agent.crt` layout.
  The peer/node binding check and its negative test are unchanged.
- **Bootstrap-cert reuse now proves the identity it keeps (#895).** Reinstalls
  derive the effective peer identity (first DNS SAN, else CN) and reuse an
  existing pair only when the key matches, the certificate is valid, and it
  chains to the installed CA; node ids are validated before minting. The
  qualification harness refuses a non-empty `--test-dir` without
  `--reuse-test-dir` and rejects stale enrollment generations from a prior run.
- **Audit-outbox adoption now covers the remaining BFF lifecycle paths and
  the last volume/VM gRPC RPCs (#706).** Volume attach/detach/resize and
  clone couple the evidence row to the volume intent or target
  materialization transaction; VM snapshot/restore and migrate couple it to
  the operation acceptance; the BFF node mutate route, volume-snapshot
  twins, VM snapshot routes, and `migrate` action now pass their ticket to
  those same service methods instead of dropping it. VM snapshot delete
  couples the `vm_snapshots` row delete. Outbox-backed coverage is now 24
  BFF routes and 30 gRPC RPCs. An accepted retry still reports accepted (so
  cleanup completion runs) without enqueueing a duplicate row, and a clone
  replay that must materialize a crashed attempt's target couples that write.
  Still direct-write: `vm.export`, images/
  templates, alerting, auth self-service, the remaining gRPC lifecycle
  RPCs, and the interceptor-denial queue (bounded loss window documented;
  see `docs/runbooks/audit-outbox.md`).
- **Audit-outbox adoption now covers the rest of the VM power family
  (#706).** `PauseVm`, `ResumeVm`, and `DeleteVm` on gRPC and the `pause`,
  `resume`, and `delete` actions of `POST /v1/vms/mutate` enqueue the
  request's audit row inside the `vm_desired_state` intent transaction. The
  operation row and `OperationStarted` remain earlier commits. This slice
  brought outbox-backed coverage to 15 BFF routes and 22 gRPC RPCs.

### Added
- **Enrollment token refusals now carry the E01 §8 codes.** A one-time
  bootstrap token records the node identity that consumed it (migration
  `0090_bootstrap_token_consumer.sql`), so enrollment can distinguish an
  unknown/expired token — or one replayed by the identity that consumed it —
  (`ENROLLMENT_TOKEN_INVALID`) from a consumed token presented by a different
  bound identity (`ENROLLMENT_TOKEN_REUSED`). Both are `PermissionDenied`
  (HTTP 403; the previous behavior collapsed everything into
  `UNAUTHENTICATED`), and the reuse path logs the recorded consumer. Tokens
  consumed before this migration have no recorded identity and stay INVALID.
  No token format or storage format changed beyond the additive nullable
  column; reusable tokens are unaffected.
- **Access-mode VLAN networks (cluster-1.0 E03, ADR-032).** A network can now
  declare one VLAN on one uplink: `vlan_id` (1–4094, immutable), `uplink_iface`,
  an optional `l2_segment_id`, `mtu` (1280–9000), `dhcp_mode`
  (`external`/`chv`/`none`), `role`
  (`management`/`migration`/`storage`/`tenant`), and `untagged`. nwd realizes
  it per host as `<uplink>.<vlan>` enslaved to the deterministic
  `br-<network_id>` bridge, with untagged VM taps; there is no trunking and no
  VLAN-aware filtering. `network.vlan.enabled` remains default-off and
  fail-closed. Uplinks must be declared in `[network.uplinks]` and are
  validated at config load (reserved interfaces, roles, IFNAMSIZ) and live in
  nwd (missing/administratively-down/`NO-CARRIER`, already-mastered,
  IP-bearing, non-physical, or too-small-MTU links refuse). nwd records whether
  it created the VLAN subinterface and deletes only its own devices; an
  operator-created `<uplink>.<vlan>` survives teardown. Bridges carry a
  `chv:network:<id>` alias that teardown verifies, including the journal-loss
  path. Migration `0089_network_vlan_fields.sql` adds the fields and
  active-only `(uplink, vlan)` / untagged-uplink indexes so a `Deleting`
  tombstone no longer reserves a live L2 identity (delete → recreate works).
  The control-plane fragment path now enforces the gate, the resolved shape,
  and identity immutability; an omitted `dhcp_mode` on an access-mode fragment
  resolves to `external` and that resolved value is what the store writes. The
  inventory advertises `vlan-access` and per-uplink MTUs only when the gate is
  on, so placement fails closed against a node that cannot realize the
  network, while an empty (pre-E03) capability list is read as legacy
  "bridge only": it admits a network only when the row is genuinely
  legacy-compatible (bridge/unclassed, `chv`/NULL DHCP, 1500/NULL MTU,
  tenant/NULL role, not migratable, no segment, no VLAN, no uplink). A bridge
  row carrying post-E03 intent is refused on that agent, since it would ignore
  the fields and run the wrong DHCP/MTU/role. Adopting an existing derived-name
  bridge fails closed unless it is
  really a Linux bridge with no other network's CHV alias, and a DHCP/DNS
  scope is refused for a topology whose `dhcp_mode` is not `chv` or for an
  unknown network; the agent surfaces a non-OK nwd scope result as an error
  instead of silently accepting it. DHCP/DNS
  scopes derive from
  `dhcp_mode`; `external`/`none` clear a stored CHV scope. **Upgrade note:**
  `0089` defaults every pre-E03 row to the host-local behavior
  (`migratable = 0`, `dhcp_mode = 'chv'`, `mtu = 1500`, untagged). A VM on a
  legacy network that could be live-migrated before this release is refused
  with `MIGRATION_UNSUPPORTED_NETWORK` until the operator declares the
  network's shared L2 (`uplink_iface`, `l2_segment_id`), sets
  `migratable = true`, and uses `external`/`none` DHCP. Enabling
  `network.vlan.enabled` does not rewrite existing network intent.
  `network.vlan.enabled` being disabled on restart preserves (does not
  re-apply) journaled access topologies and keeps nwd serving; that replay
  restores journal/state but does not re-verify the kernel datapath (bounded
  to gate-off + reboot with no live VMs). The uplink exclusion depends on the
  explicit reserved-interface list plus a denylist of known virtual link kinds.
  This is an unreleased branch: `TopologySpec.vlan_device_owned` (field 19) has
  no mixed pre-release upgrade path, and migration `0089` is final rather than
  re-created, so a database from an earlier unreleased `0089` must be rebuilt.
  Verified by
  workspace unit/handler tests and a root-only host fixture in a private
  network namespace (5/5: tagged bond uplink, untagged uplink, untagged tap
  ownership, operator-created device survival, alias-gated bridge teardown);
  cross-host ping, real switch 802.1Q, real dnsmasq, VLAN live migration, and
  KVM guest traffic are **not** run and are not claimed. Evidence:
  [`docs/evidence/cluster-1.0/E03-vlan-networking.md`](docs/evidence/cluster-1.0/E03-vlan-networking.md).
- **WebUI and docs for access-mode VLAN networks (#517 follow-up).** The
  network create/edit modal now exposes access mode (host-local bridge, tagged
  VLAN, or untagged uplink), VLAN ID, uplink, MTU, DHCP mode, L2 segment,
  migratable, role, and untagged. Client validation enforces VLAN 1-4094, MTU
  1280-9000, an uplink for access-mode networks, and an L2 segment for
  migratable networks. Tagged creates send `vlan_id`, `uplink_iface`,
  `dhcp_mode`, `l2_segment_id` (when provided), `mtu`, `migratable`,
  `untagged`, and `role`; untagged creates omit `vlan_id` and send
  `untagged: true`. Edit mode populates the stored identity, disables
  `vlan_id`, `uplink_iface`, and `role`, and sends only mutable fields; an
  `l2_segment_id` is locked once set but may be set once from NULL. Client
  validation also rejects CHV DHCP combined with `migratable` or an L2
  segment, matching the BFF's `DHCP_MULTI_HOST_FORBIDDEN` refusal. BFF
  refusals
  (`VLAN_INVALID`, `UPLINK_MISSING`, `FEATURE_DISABLED`, and related codes)
  surface in the modal error area. The network list adds VLAN and uplink
  columns; the detail page adds a read-only L2 access section with VLAN,
  uplink, segment, MTU, DHCP mode, role, untagged, and migratable. New Vitest
  coverage pins the form fields, client range checks, exact create/update
  payloads, identity disabling, and error display. BFF and chvctl contract
  tests pin `vlan_id` 0 and 4095 to `VLAN_INVALID`. The chvctl CLI spec now
  documents the real E03 create/update flags instead of claiming VLAN support
  does not exist. Refs #517.
- **Offline `local`→`nfs` volume migration (cluster-1.0 E08, P6-1 port).**
  `POST /v1/volumes/migrate` and `chvctl volume migrate` copy a detached raw
  volume to a validated NFS export with SHA-256 verification, an atomic
  no-replace commit, a single-transaction class/format/generation swap, and a
  reaper for stale copies and temps. The path is offline and source-retained:
  it refuses a running VM or an attached volume, keeps the source authoritative
  until commit, and makes no zero-downtime claim. Placement reuses the E07
  portable `export_ref` registry (`#1099`) rather than inventing
  dataset/fsid lineage or `storage_pool_ref`; committed-final restart recovery
  verifies/adopts a matching digest and accepts deterministic lease
  convergence after an accept crash. `0103_volume_migrations.sql` adds the
  durable one-live-copy journal. Evidence is unit/contract only; the epic's
  3-node and 5-node KVM lanes were not run.
- **Shared-storage live migration, lab lane (cluster-1.0 E09).** A
  memory-only migration mode for `nfs` volumes an operator has marked
  migratable: `POST /v1/vms/mutate` `action: migrate` with
  `mode: shared_storage_memory` (and `chvctl migrate start --mode`). The
  control plane commits a `handoff_prepared(E+1)` ticket per volume in one
  transaction, creates a grant-less destination standby, has the receiver bind
  exactly its `[migration] advertise_address` inside the configured
  `network_cidr`, and only then invokes `send_migration`; the destination's
  first write promotes the ticket and the CP commits placement atomically with
  `Completed`. Nothing is rolled back after the send: the outcomes are forward
  completion or the terminal `NeedsAttention`. The source agent persists a
  durable `migration_intent` immediately before `send_migration`, and
  reconciliation never auto-starts or restarts a VM whose intent is
  unresolved. Preflight refusals answer 409 with a stable `MIGRATION_*` code,
  and `0087_migration_ticket_owner.sql` adds per-operation ticket ownership
  and one non-terminal migration per VM.
  Two-node nested-KVM proof is recorded in
  `docs/evidence/cluster-1.0/E09-live-migration.md`; 3-/5-node qualification,
  blackout SLO, and runtime capability negotiation are `E09-qual`.
- **Interim `nfs` storage class (cluster-1.0 E07).** The `nfs` class now
  carries a validated export identity through create, open, and destroy;
  a control-plane lease grants a single write epoch; a stord export witness
  refuses an open without the exact committed grant; and the agent acquires
  before open and releases only after a confirmed close. The renewal worker
  implements the D-CL1 pause → stop → `write_unfenced` ladder and a
  `ReportVolumeLeaseViolation` CP surface that durably closes an owned claim
  as `suspect`. Startup reconstructs live-open authority from persisted hints
  and the rebuilt attachment projection in every composition (the legacy
  composition passes the VMs its runtime lists), so a surviving VM is still
  enforced after an agent restart. Lease-loss enforcement records a durable
  per-VM fence; every automatic start, re-create, and create path honours it,
  and an explicit `StartVm`/`RebootVm` boots a fenced VM only after re-reading
  the CP row for every attached `nfs` volume (current epoch owned by this node,
  `held`, unexpired, fail-closed) in both authority modes; legacy `ResumeVm`
  applies the same gate but never lifts the fence. The Core executor
  itself consults the fence and admits only the operation-scoped authorization
  persisted before submission. Delete clears the fence on every path. Destroy
  requires a
  released/expired lease and a caller-supplied `expected_generation`: the BFF
  compares it to the current volume generation inside the tombstone
  transaction, journals it on the operation (migration
  `0084_operations_expected_generation.sql`), and the agent requires equality
  with its last observation; dispatch backfills that observation over the
  side-effect-free `ObserveVolumeGeneration` RPC for volumes created or
  attached before the agent recorded generations. A same-key delete retry
  replays only the identical payload; a retry that presents a different
  `expected_generation` is a typed 409 `CONFLICT`. A tombstoned (`Deleting`)
  volume refuses new lease acquisition **and renewal** in the grant/extension
  transaction (`NFS_VOLUME_DELETING`), closing the acquire- and
  renew-after-dispatch races. A standalone create closes its provisioning
  session and releases its lease instead of leaving the volume leased to the
  creation node; an identical retry repairs a leftover session — including an
  in-band `NOT_FOUND` close — rather than opening a second one. The witness
  release presents the same locator contract the open used, so a close no
  longer strands a `held` lease file on the export. Verified by unit and
  integration tests plus a two-node nested-KVM lab lane over a real NFS export
  (create with a witness-backed epoch-1 lease, cross-node byte-identical
  visibility, generation- and lease-gated destroy, full cleanup). Not yet
  wired: attaching an existing `nfs` volume through the CP attach carrier (it
  still sends only the backend class), so attach/detach of `nfs` volumes is a
  documented v1 limitation owned by E09. No 3-node/5-node or bare-metal lane
  has run, a stopped VM keeps its lease until detach/delete, and no multi-host
  capability is claimed.
- **Node transport and identity (cluster-1.0 E01).** Nodes now hold paired
  node-client and node-server certificate identities, minted at enrollment and
  rotated together in process: a rotation stages a complete `current`/`previous`
  generation, commits by pointer rename, and keeps the old identity serving
  until the swap succeeds. Ordinary startup considers only `current`/`previous`
  (plus the legacy cache/flat layout) and requires a recovered certificate's
  subject CN to name the configured/cached node id; pointerless adoption is
  limited to marker-gated enrollment finalization. The agent serves gRPC over
  TCP mTLS with an exact control-plane client CN and refuses any CA bundle
  whose trust set contains the enrolled node CA. The control plane dials
  per-node TCP endpoints over a pooled, generation-evicted channel and
  independently requires the presented node-server subject CN to equal the
  dialled node id (a matching DNS SAN with a different CN is refused).
  Rotation recovery from a lost response is single-use and limited to a 24 h
  window: the predecessor proof is consumed, the displaced current credential
  is promoted, and an expired or replayed predecessor cannot rotate. Node
  removal revokes the whole recorded lineage (current, predecessor, and every
  issued serial) in the tombstone transaction, already-tombstoned nodes remain
  remediable, and volume/network reports from a removed node are refused like
  VM/node reports. Multi-host remains **unqualified**: the evidence is
  unit/contract tests plus a nested-KVM lab capture, not bare-metal or
  3/5-node qualification.
- **Node lifecycle completion (cluster-1.0 E02).** Nodes now have a durable
  removal tombstone: `RemoveNode` (admin-only gRPC/`POST /v1/nodes/mutate`/
  `chvctl node remove`) refuses unsafe removals with typed
  `NODE_REMOVAL_UNSAFE`/`NODE_NOT_FOUND`/`DRAIN_BLOCKED` responses, journals
  graceful `StopVm` then `ForceStopVm` for workloads still observed running,
  and only tombstones after observed `Stopped`; an unreachable node is refused
  until E12 supplies a confirmed power-off. The same transaction refuses while
  a non-stop operation is still in flight, fails every queued node/VM
  operation with `NODE_REMOVED`, revokes the recorded certificate serial, and
  prevents late reports or re-enrollment from resurrecting a removed id.
  Drain, maintenance (with `force` + reason), pause, resume, and
  exit-maintenance now enforce typed lifecycle guards, and removed nodes are
  excluded from placement, health, metrics/totals, console routing, lists, and
  the WebUI node detail actions.
- **`chvctl` now verifies the control plane build before driving it
  (#856).** The control plane exposes an unauthenticated
  `GET /api/v1/version` build-identity probe, and every `chvctl` command
  except `version` compares both builds before dispatch: same-schema skew
  warns on stderr, an incomplete build identity (empty or `"unknown"`
  version/commit) warns that compatibility cannot be verified instead of
  claiming a match, a different `api_schema` is refused unless
  `--allow-version-mismatch` is passed, and a server that does not expose
  the endpoint is reported as unverifiable. `chvctl version` now prints the
  server identity on a second line.

### Fixed
- **The KVM qualification harness now waits for `TenantReady` after a
  supervised-child or agent restart.** m4.4, m4.5 (Leg C and Leg G) and m4.7
  (F3/F4 retries) create VMs immediately after such a restart. The health tick
  that observes the child down reports `Degraded`, and the agent reports
  `TenantReady` again only on a later 5 s tick, so creates inside that window
  were refused with `PLACEMENT_UNSATISFIABLE ... lifecycle state is Degraded`
  (runs 48903981698 and 48913210110). The scenarios now poll the control
  plane's observed node state (bounded at 60 s, pinned to the deployed node)
  before those creates; a node that stays `Degraded` still fails the leg. This
  is harness-only: no product code, placement rule, or readiness check changed.
- **A restarted agent reports inventory on its first tick.** The periodic
  inventory and service-version report only fired every 30 s, counted from
  process start. The control plane marks a node's inventory stale after
  45 s and refuses placement, so after an agent restart a healthy node could
  answer `PLACEMENT_UNSATISFIABLE: inventory is stale` for up to ~30 s. The
  report now also fires on the first tick after startup and then every 30 s.
- **`chvctl` exits quietly when its stdout reader closes (#909).** Rust
  ignores `SIGPIPE`, so `chvctl task list | head` panicked from `println!`
  with "failed printing to stdout: Broken pipe". The binary now restores the
  OS-default `SIGPIPE` disposition before parsing or writing, so a closed
  reader terminates it with the conventional 141 status and no panic text.
- **Installer and qualification follow-ups from the #895 review.** Both
  installers now write `openssl -extfile` contents to real temporary files
  instead of process substitutions, which `sudo` can close when the installer
  re-execs (descriptors >=3) and which would otherwise mint a cert without the
  node-id SAN. `deploy.sh` refuses a symlinked `--test-dir` before writing
  identity material or cleaning the tree, and the offline harness invariants
  now guard both properties.
- **A permanently refused agent report can no longer wedge the pending
  control-plane queue.** When a queued `VmStateReport` hits a deterministic
  `NOT_FOUND` — e.g. the control plane no longer has the VM row after a
  restart or removal — the agent now drops that message with a bounded WARN
  and continues in order, instead of retrying it every tick forever and
  blocking the `NodeStateReport`/inventory reports behind it (which left the
  node `Unreachable`). Retryable statuses and transport failures still stop
  the drain and re-queue the remainder. Undecodable persisted payloads are
  treated as permanent because they can never decode on retry. The store also
  reports a missing `vms` row as `entity="vm"` even when the report still
  carries a valid `node_id`, instead of mislabeling it `node not found`.
- **`chv-node` now declares the tools its daemons actually invoke, and the
  packaged stord allowlist covers the agent's VM disk directory.** A
  package-only install previously started `chv-agent`/`chv-nwd`/`chv-stord`
  without the external runtime tools, so VM creation silently produced a guest
  with no cloud-init/network config (the seed-ISO builder warns and continues
  rather than failing creation), `dhcp_mode = "chv"` could not serve, and
  qcow2 seeding failed at the storage daemon. The .deb now hard-depends on
  `dnsmasq-base`, `genisoimage`, and `qemu-utils`; the .rpm hard-depends on
  `dnsmasq` and `qemu-img` and recommends `genisoimage`/`wireguard-tools`
  because both are EPEL-only. `dnsmasq-base` avoids installing/enabling the
  distro `dnsmasq.service` that competes with `systemd-resolved`. The shipped
  `stord.toml` allowlists `/var/lib/chv/agent/vms` (not the whole agent data
  directory, which also holds identity keys and the core DB) so stord can
  materialize a VM disk under `vms/<vm_id>/`. The postinstall also warns when
  the external VMM (checked at the configured `/usr/bin/cloud-hypervisor`), the
  firmware, or a runtime tool is missing instead of leaving the first VM boot
  to fail silently.
- **The volume-lease supervisor tests no longer flake on the coverage
  lane.** Their condition helper now also waits for `spawn_blocking` cache
  persistence with a real-time deadline instead of exhausting a fixed yield
  count while the blocking pool is still writing.
- **Succeeded volume deletes no longer linger as `Deleting` in volume
  list/get (#887).** Once a `DeleteVolume` operation reaches terminal
  `Succeeded`, `POST /v1/volumes` and `/v1/volumes/get` treat the retained
  `volumes` row as an internal tombstone: the list omits it (the pagination
  count uses the same live projection) and get returns 404. A delete that is
  still in flight or that terminally `Failed` stays visible for inspection
  and remediation, but a repeated terminal delete does not dispatch again.
  Only a direct API request repeating the original `expected_generation`
  replays the recorded terminal outcome; `chvctl` re-reads the bumped
  generation, so after a terminal failure its rerun gets a 409 `CONFLICT`,
  and after success the get returns 404 (an explicit retry path is tracked
  in #522). The predicate lives in the new `live_volumes` view (migration
  `0088_volume_delete_tombstone_live_view.sql`), mirroring `live_vms`; the
  delete route still reads the physical row so the identical direct-API
  payload can replay its recorded outcome, and task history stays anchored.
  Regression tests cover list/get, in-flight/failed visibility, replay,
  cluster storage accounting, VM attachment projections, and cross-tenant
  tombstone visibility.
- **Release latest-channel selection is now explicit and verified.**
  `.github/workflows/release.yml` passes `make_latest` to
  `softprops/action-gh-release` (`true` for stable, `false` for an RC) and
  runs `scripts/release/verify-latest-channel.sh` after publication. The
  script verifies the published tag via `/releases/tags/{tag}` (HTTP 200,
  `prerelease=true` for an RC and `false` for stable) before trusting
  `releases/latest`, then polls that endpoint with bounded retries. Stable
  must be served as latest; an RC must not be, and the non-latest state must
  persist for a settle window so a single stale response cannot pass. A
  latest 404 is accepted only after the tag endpoint returned 200, so a
  missing or unauthorized repository cannot fail open. It also rejects
  `--settle > --attempts`, caps the retry/settle knobs, and requires a real
  delay between RC settle polls so they cannot read the same stale replica
  back-to-back.
  This hardens the metadata path behind the `v0.4.0-rc.16` incident: the RC
  was published with `prerelease=false` and became `releases/latest`; on
  2026-12-11 the prerelease flag was corrected and `v0.3.0` was explicitly
  restored with `gh release edit v0.3.0 --latest`, without rewriting rc.16
  artifacts. The offline contract test
  `tests/scripts/release-latest-channel.sh` is wired into CI.
- **VM and volume observed generations now track the control plane's
  authority (#860, #876).** Legacy lifecycle acknowledgements (start, stop,
  reboot, pause, resume, resize) and core-managed projections adopt the
  dispatched `desired_state_version` instead of leaving the create-time value
  or the unrelated Core `resource_version` in the cache, and an agent restart
  rebuild preserves the last observed generation. Agent volume telemetry now
  reports raw disks that exist only in `vm_attachments`, freezing each disk's
  attach generation (including `CreateVm`) so a later VM power op cannot move
  it, and also reports created-but-never-attached volumes. Legacy reconcile
  create freezes that generation only for a disk genuinely attached for the
  first time; recover/recreate (which re-open already-attached disks) and a
  pre-fix attachment with no recorded generation pass no generation, so an
  unknown one stays empty (visible drift) rather than adopting the VM's
  current intent generation. A failed create records a per-VM
  known-volume marker, with the generation known for the disk (empty when
  unknown), that survives the unwind and restart, so the retry still treats
  the boot disks as pre-existing instead of freezing the newer power-op
  generation. The marker is deliberately kept outside
  `volume_generations` (whose ID set must match `volume_fragments` because a
  raw boot disk has no volume fragment); the legacy NodeCache migration
  declares and ignores it, and a known per-attachment generation is
  preserved rather than downgraded to unknown. A confirmed detach/delete
  removes the volume from the attachment and reported inventory before the
  agent acks. Succeeded
  `DetachVolume` converges the observed row to `Available` (the steady
  runtime state the next agent tick reports for a known, unattached volume)
  and `DeleteVolume` to `Deleted`, both at the mutation generation with
  health cleared rather than fabricated. `DeleteVm`'s retained volumes keep
  `desired_status = 'Detached'` (what the BFF shows as intent) while the
  observed row converges to `Available`. VM and volume observed generations
  are monotonic maxima in both the cache and the legacy runtime record, so an
  older completion cannot regress a newer one under concurrent dispatch; a
  stale runtime failure only advances backoff and never stamps `Failed` on
  the newer generation, and the
  VM and volume observed-state upserts reject stale lower-generation
  reports (volumes also cannot resurrect a succeeded-delete tombstone). The
  ADR-009 volume drift gauge selects through `live_volumes` so only
  succeeded-delete tombstones are excluded. Regression tests cover healthy
  VM/volume convergence including a composition through the agent's real
  telemetry struct, a genuinely lagging volume, create/start generation
  propagation, restart preservation, attachment-only and created-volume
  reporting, pre-fix caches plus a power op (rebuild, reconcile create,
  failed-create retry, recover and re-create), known-generation preservation
  through the failed-create, recover and re-create paths, the migration
  round-trip for a raw-disk marker without a volume fragment, out-of-order
  completion at the
  cache, runtime and store, detach/delete convergence and steady state,
  tombstone exclusion and in-flight visibility, stale telemetry resurrection,
  and attach→detach→delete.
- **Succeeded `DeleteVm` no longer leaves permanent VM drift (#855).** The
  delete completion transaction now stamps the retained tombstone's
  `vm_observed_state` row (`runtime_status = 'Deleted'`, observed generation
  converged to the delete's desired generation, health/error cleared), and
  the ADR-009 VM drift gauge selects through `live_vms` so succeeded-delete
  tombstones are excluded. The observed-state upserts and generation acks
  also refuse to write to a succeeded-delete tombstone, so at-least-once
  agent telemetry captured before the delete cannot resurrect it or create a
  new `Running` row. This fixes rc.12 hosts where every deleted VM counted as
  drift forever. Regression tests cover the store completion hook (normal and
  guarded no-op paths), the excluded-tombstone and still-live-VM orchestrator
  drift cases, and stale telemetry arriving after completion with and without
  a pre-existing observed row.

### Documentation
- **Governance records now match live tag protection.** The `protect-tags`
  ruleset has one bypass actor, the repository-admin role; the governance
  docs claimed zero, and `apply-tag-protection.sh` omitted `bypass_actors`, so
  a routine re-apply would have silently removed the live bypass and broken
  the next tag cut. The script now declares the bypass, and `GOVERNANCE.md`,
  `MAINTAINERS.md`, `docs/governance/BRANCH_PROTECTION.md`, and
  `docs/governance/REPOSITORY_HARDENING.md` record it. `verify-settings.sh`
  prints the live bypass actors.
- **Release status now points at the published `v0.4.0-rc.16` candidate.**
  [`docs/release/current-status.md`](docs/release/current-status.md) records
  the rc.16 publication time, its artifact filenames, and that no exact-tag or
  Stage C field-window evidence has run. It also records that rc.15 was
  superseded on 2026-12-07 before any field day when the security fixes
  (#846/#841) landed, that the rc.16 tag was re-cut from `b8f6b860` to
  `628e412b` before publication, and that the rc.16 signature and all eight
  checksums verify. The README and `docs/DEPLOYMENT.md` install pins move to
  rc.16, and the field qualification plan gains the rc.15 → rc.16 amendment.

## [0.4.0-rc.16] - 2026-12-07

### Security
- **`serde_json` 1.0.157 fixes two advisories in the shipped lockfile
  (#846).** RUSTSEC-2026-0650 lets a crafted
  `$serde_json::private::RawValue` payload bypass the 128-level nesting limit
  and overflow the stack while parsing `Value` from untrusted input (the BFF
  parses untrusted JSON request bodies). RUSTSEC-2026-0649 lets deserializing
  `RawValue` from a `Map` skip JSON validation; no in-tree code uses
  `serde_json::value::RawValue`, but both are fixed in the same patch bump.
- **`rustls` 0.23.48 carries the additional TLS 1.3 early-data fix for
  GHSA-2mjx-qc3c-rqvc (#841).** The workspace keeps the ring provider, which
  0.23.48 deprecates only in favour of a post-quantum-capable provider; the
  construction sites record that choice with a scoped `#[allow(deprecated)]`
  instead of pinning rustls below the security fix. The control-plane TLS
  setup now shares one `CryptoProvider` between the server config and the
  client verifier. Also bumps `http` to 1.6.0 and `sysinfo` to 0.40.5.

### Changed
- **The metrics crates move as one family (#847).** `metrics` 0.25.1 and
  `metrics-exporter-prometheus` 0.19.0 must match, because the exporter's
  recorder implements the `metrics` version the workspace records through;
  the previous split left two `metrics` versions and failed to compile. The
  unused direct `metrics-util` dependency is removed (`metrics-util` 0.21
  arrives transitively), and Dependabot now groups the three crates.
- **WebUI toolchain refresh (#839).** `svelte` 5.60.2, `vite` 8.4.1,
  `@playwright/test` 1.65.2, `@sveltejs/vite-plugin-svelte` 7.3.3, and
  `svelte-check` 4.7.9.

### Internal
- The monitoring-store write-contention test now uses a busy timeout above its
  readiness bound, so a late-scheduled writer parks on the lock instead of
  returning `SQLITE_BUSY` (#845), and its readiness gate counts in-use
  connections instead of requiring zero idle connections: sqlx can leave a
  fourth connection idle while both writers are parked (follow-up to #845).
  The gate also commits a real change, so a regression to a deferred
  transaction fails immediately with a precise message. This is the recurring
  `chv-monitoring-store` CI failure; production timeouts are unchanged.
- GitHub Actions pins refreshed within their major tags (#848), and the
  unused `glob` devDependency moves to 15 (#840).

## [0.4.0-rc.15] - 2026-12-06

### Fixed
- **A generation-fence refusal is now typed and terminal (#801 follow-up).**
  The agent tags the journaled-generation refusal with
  `chv-refusal-reason: stale-generation` in gRPC status metadata, and the
  node client maps it to `ChvError::StaleGenerationRefused` instead of
  flattening every `failed_precondition` into a retryable `Internal`. When
  no newer intent is on record (a control-plane restore below the agent's
  journal high-water), the orchestrator now leaves the operation
  `Stale`/`STALE_GENERATION` with the agent's cause, instead of retrying a
  deterministic refusal until the retry budget runs out. Unmarked
  `failed_precondition` statuses — several are explicitly retryable — keep
  the existing flattening and retry path. The refusal is relayed with the
  same marker on the way out, so a multi-hop refusal stays terminal.
- **VM power mutations now commit their audit evidence atomically (#706
  PR 6).** `POST /v1/vms/mutate` for the `start`, `stop`, `poweroff`, and
  `restart` actions, and the gRPC `StartVm`/`StopVm`/`RebootVm` RPCs, now
  enqueue the request's pre-minted audit-outbox row inside the power-state
  intent transaction (`set_vm_power_state`), so the `vm_desired_state`
  write and its evidence commit together or not at all. The in-process BFF
  adapter threads the request ticket through `MutationService::mutate_vm`
  into the lifecycle service, and the gRPC handlers use the adopted wire
  macro; an enqueue failure rolls the intent back (no state change without
  its evidence). The operation row and `OperationStarted` event remain
  earlier, separate commits, as documented for the other adopted
  intent-anchored paths. Outbox-backed coverage is now 15 BFF routes and
  19 gRPC RPCs.
- **BFF VM and volume lifecycle mutations now commit their audit evidence
  atomically (#706).** `POST /v1/vms/create`, `/v1/vms/delete`,
  `/v1/vms/resize`, `/v1/volumes/create`, and `/v1/volumes/delete` write
  the mutation in one SQLite transaction; the audit-outbox row is now
  enqueued inside that transaction (`commit_adopted_mutation`), so a crash
  after the handler returns can no longer leave an unaudited mutation.
  These join the nine BFF routes already outbox-backed (fourteen total);
  the remaining direct-write surfaces are listed in
  `docs/specs/component/audit-log.md`.
- **Lifecycle ordering is fenced on the agent's journaled generation (#801).**
  The #798 fix stopped the control plane from dispatching or retrying a
  lifecycle intent a newer accepted mutation had overtaken, but a dispatch
  RPC already in flight at the agent could still apply last: the agent's
  optimism is an arrival-time version probe, so an older RPC released after
  the newer mutation reads the post-newer version and passes the version
  CAS. Every legacy lifecycle submission already carries the control plane's
  monotonic `legacy_generation`; the Core journal now refuses a new
  submission whose generation is below the highest already journaled for the
  same VM (`StaleGeneration`, surfaced as `failed_precondition`) inside the
  accepting transaction, before any desired state or operation is written.
  Exact replays and create re-drives (the `requeue` primitive) are exempt, so
  retries stay idempotent. A dispatch refused for this reason is marked
  `Stale` by the orchestrator instead of consuming the retry budget.
  Regression coverage holds the older `StartVm` at
  the agent past a newer `StopVm`'s acceptance and asserts the stale start is
  rejected and the newer stop's desired state survives.
- **Network observed state is now reported from `nwd` topology (#794).** On
  core-managed deployments the agent never received the legacy network
  desired-state fragment, so `network_observed_state` stayed empty and
  networks rendered `unknown`/`Pending` while `/v1/overview` always showed
  `0/N` healthy networks. The agent now reads `nwd`'s authoritative
  `ListNamespaceState` each tick and reports `ensured` topologies as
  `Ready`/`healthy`, everything else as `Pending`/`degraded`; fragment-only
  networks are still reported alongside a partial topology, and fragments are
  the sole source when `nwd` is unreachable or owns no topology. Observed
  generation `0` (no fragment/ack) no longer erases a previously acked
  generation. The overview/node/metrics/import/cluster health reads compare
  `health_status` case-insensitively, so existing `Healthy` rows count.
  Runtime and health are now truthful for core-managed networks, but
  generation convergence for them remains a separate gap (no ack path), so
  they may still be counted as drifted.
- **Desired and observed VM power state are now distinct (#799).**
  `/v1/overview` reports `vms_desired_running`, `vms_observed_running`,
  `vms_observed_known`, and `vms_observed_unknown`; the compatibility
  `vms_running` field keeps its observed-known meaning. The VM list/detail
  API returns `desired_power_state`, `observed_power_state` (JSON `null`
  when there is no real observation), and `power_state_source`, and the UI
  qualifies a non-observed state as `(desired)` or `(authority)` on the VM
  list, detail header, inspector, node hosted-VM table, and dashboard instead
  of presenting the control-plane projection as an observation. An
  unobserved VM now renders `unknown` rather than a fabricated
  `stopped`/`running`; its nav status is no longer `stopped`, and console /
  shutdown / poweroff / restart / migrate require a real observation.
  Note that on core-managed deployments `vms_running` still reads `0` (all
  agents report health `Unknown`), so use `vms_desired_running` for the
  projection. Empty and case-variant `Unknown`
  health values are now treated as unobserved rather than healthy or
  running. The operator docs explain how to answer "is this VM actually
  running?" on core-managed deployments, where agents report the Core
  projection with health `Unknown`.

### Documentation
- **CODEOWNERS now uses the `@o3kio/devs` team (#665).** The `devs` team
  was attached to `o3kio/chv` with write (`push`) permission and every entry
  in `.github/CODEOWNERS` moved from the individual `@zoorpha` /
  `@senolcolak` handles to the team. The team contains exactly the two
  active maintainers, the team is visible, and `protect-main` still
  requires code-owner review. `CODEOWNERS_TEAMS.md`, `GOVERNANCE.md`,
  `MAINTAINERS.md`, and `REPOSITORY_HARDENING.md` record the verified state
  and the rollback path.
- **Release status now points at the published `v0.4.0-rc.14` candidate.**
  [`docs/release/current-status.md`](docs/release/current-status.md) records
  the rc.14 publication time, its artifact filenames, and that no rc.14
  evidence lane has run. It also records that rc.13 was superseded on
  2026-12-06 before any field day when #792/#336 landed. The README and
  `docs/DEPLOYMENT.md` install pins move to rc.14, and the field
  qualification plan gains the 2026-12-06 amendment.

## [0.4.0-rc.14] - 2026-12-06

### Fixed
- **Deleted VMs are hidden from operator surfaces and their volumes are
  retained (#792).** Once a `DeleteVm` operation reaches terminal `Succeeded`,
  the VM disappears from `GET /v1/vms/get`, the VM list, and the
  overview/metrics counts, as well as the node/host, quota, template, and
  network attachment views. The physical `vms` row is retained as an internal
  tombstone so a retried delete replays the recorded 200 outcome instead of
  surfacing a 500, and a delete that terminally fails stays visible as
  `Failed`. Volumes attached to the deleted VM are detached — their
  `volume_desired_state.attached_vm_id` is cleared with the usual generation
  bump — but never deleted; the backing files remain until an explicit
  `volume delete`. The VM's DHCP reservation is released by removing exactly
  its guest MAC from `dnsmasq-<network>.hosts` after the tap detach, with an
  empty MAC, a missing hosts file, or an already-removed MAC treated as a
  successful no-op.
- **Delete tombstones are excluded consistently from quota, attach, and
  monitoring enrollment paths (#792 review).** Quota enforcement now joins
  `live_vms`, so a succeeded delete frees a slot while a failed delete still
  consumes it; `AttachVolume` rejects a target VM whose delete succeeded at
  accept time and again inside the attachment write itself (closing the
  accept-to-write race), and monitoring-agent claims/enrollment refuse
  tombstones. The delete completion helper also guards its terminal operation
  update to `DeleteVm`/`resource_id`/non-terminal status and detaches volumes
  only when it wins that transition, and its success log now distinguishes
  an actual detachment from a completion that detached nothing.
- **BFF cache prefix invalidation now actually removes entries.** The
  `moka` cache was built without `support_invalidation_closures`, so every
  `invalidate("vms:" | "overview" | ...)` call silently failed and callers
  could read a stale list or count for the cache TTL. Invalidation now runs
  immediately, which is what makes delete completion visible on the next
  read.
### Changed
- **Credential encryption now requires a dedicated key file, and the
  `CHV_JWT_SECRET` fallback is gone (#336).** The control plane encrypts S3
  credentials and NetBox API tokens with a key resolved in this order:
  `[secrets] credential_encryption` > `[secrets] credential_encryption_file`
  > `CHV_ENCRYPTION_KEY_FILE` > `CHV_ENCRYPTION_KEY` (deprecated, retained for
  container/env deployments). The preferred source is a new
  `/etc/chv/encryption.key` (exactly 64 hex characters, mode `0600`, owned by
  the service user). Key files must be regular files — symlinks, directories,
  special files, group/world permission bits, and empty/short/non-hex contents
  fail closed with an actionable error that names the path and required mode.
  `install.sh`, `quick-install.sh`, and the package postinst mint the key file
  and migrate a legacy `CHV_ENCRYPTION_KEY=...` env file by copying the value
  verbatim; `encryption.env` now only contains
  `CHV_ENCRYPTION_KEY_FILE=/etc/chv/encryption.key`. `CredentialKeySource`
  now reports `DedicatedKey`/`DedicatedKeyFile`/`DedicatedKeyEnv` and no longer
  has a JWT fallback. The JWT signing secret is never consulted.

### Migration
- A deployment with neither a dedicated key nor key file now **fails closed**
  instead of silently encrypting under `CHV_JWT_SECRET`: credential writes are
  rejected and previously encrypted rows cannot be decrypted. Operators whose
  ciphertext was written under the old JWT fallback must set
  `/etc/chv/encryption.key` to the old `CHV_JWT_SECRET` value (same
  derivation, so existing ciphertexts stay readable), or mint a fresh key and
  re-enter the S3/NetBox credentials. Pre-#335 hosts with only
  `CHV_ENCRYPTION_KEY=...` in `/etc/chv/encryption.env` keep working and are
  migrated automatically by the installers. See
  [`docs/runbooks/control-plane-dr.md`](docs/runbooks/control-plane-dr.md).

### Documentation
- **Release status now points at the published `v0.4.0-rc.13` candidate.**
  [`docs/release/current-status.md`](docs/release/current-status.md) records
  the rc.13 publication time, its artifact filenames, and that no rc.13
  evidence lane has run. It also states that rc.13's Stage C window is
  expected to close without qualification when the pending #792/#336 product
  changes land, requiring `v0.4.0-rc.14`. The README and `docs/DEPLOYMENT.md`
  install pins move from rc.12 to rc.13.
- **Governance records now state the real team and environment-reviewer
  status (#665).** [`docs/governance/CODEOWNERS_TEAMS.md`](docs/governance/CODEOWNERS_TEAMS.md)
  records that the `o3kio` `devs` team exists with `@senolcolak` and
  `@zoorpha` as members but is not attached to `o3kio/chv` (no repository
  access), so `.github/CODEOWNERS` keeps the individual handles. The
  CODEOWNERS switch is deferred until after the broad announcement. The same
  change records that all four release environments (`rc`, `production`,
  `rc-repo`, `production-repo`) have required reviewers `@zoorpha` and
  `@senolcolak` with `prevent_self_review=false`, and corrects the
  governance and maintainer documents that still described those environments
  as unconfigured. The `o3kio` organization still has a single owner,
  `@senolcolak`.

## [0.4.0-rc.13] - 2026-12-05

### Documentation
- **README now leads with a product tour built from real screenshots.** Four
  dark-theme images come from the real SvelteKit UI and Rust BFF through the new
  `scripts/screenshots/` harness; `docs/assets/readme/PROVENANCE.md` records the
  capture command, sanitization, and limitations. The README keeps the
  stable/candidate distinction, single-host envelope, and missing
  backup/restore boundary explicit. The Architecture Designer subtitle and the
  serial-console labels were corrected to match shipped behavior.
- **Install quickstarts now pin the current candidate and require a working
  WebUI.** `README.md` and `docs/DEPLOYMENT.md` pin
  `INSTALL_CHV_VERSION=0.4.0-rc.12` until `0.4.0` is stable and explain that
  an unpinned run resolves `0.3.0` (no current WebUI); the
  `docs/DEPLOYMENT.md` verification now uses the API-only login plus bearer
  token. The package guides now state that
  `.deb`/`.rpm` installs are layout-only and seed no admin login. The analysis
  and phased plan live in
  [`docs/plans/2026-12-03-quickstart-installation-docs-refresh.md`](docs/plans/2026-12-03-quickstart-installation-docs-refresh.md).
- **Installation documentation now has a canonical entry point and one release
  status page.** New [`docs/install/README.md`](docs/install/README.md) routes
  operators by tier and compatibility, [`docs/install/quickstart.md`](docs/install/quickstart.md)
  is the step-by-step qualified path, [`docs/install/installer-reference.md`](docs/install/installer-reference.md)
  documents every installer flag, environment variable, trust check, and port,
  and [`docs/release/current-status.md`](docs/release/current-status.md) is the
  single source for the stable release, the candidate, its evidence, and its
  qualification state. `README.md`, `docs/DEPLOYMENT.md`, and
  `docs/install/from-github-release.md` now link those canonical pages for
  installation paths and release state.
- **Advanced package installs, upgrade, and troubleshooting now have their own
  runbooks.** [`docs/install/debian-ubuntu.md`](docs/install/debian-ubuntu.md)
  and [`docs/install/rhel-rocky-alma.md`](docs/install/rhel-rocky-alma.md)
  document the layout-only package path end to end; new
  [`docs/install/upgrade.md`](docs/install/upgrade.md) covers backups, the
  ordered restart, and historical transitions, and new
  [`docs/install/troubleshooting.md`](docs/install/troubleshooting.md) maps
  install and bring-up symptoms to checks. `docs/PACKAGING.md`,
  [`docs/install/uninstall.md`](docs/install/uninstall.md), and
  [`docs/install/channels.md`](docs/install/channels.md) were corrected to
  match package behavior (conffiles, removal, signatures, and channel
  ordering).
- **The installer's closing banner now describes the bootstrap token
  accurately.** It is one-time; the API-seeded path leaves its expiry unset,
  and only the sqlite fallback sets a one-hour expiry. `scripts/install.sh`
  previously claimed a fixed one-hour validity for both paths.
- **Install documentation now has a link guard and a verification record.**
  New [`scripts/check-docs-links.py`](scripts/check-docs-links.py) validates
  repository-relative links and GitHub heading anchors across `README.md`,
  `docs/install/`, `docs/DEPLOYMENT.md`, `docs/PACKAGING.md`, and
  `docs/release/current-status.md`; the CI `Documentation links` job and
  `make docs-check` run it. The
  [verification record](docs/evidence/install-docs/2026-12-03-rc12/verification.md)
  separates the static checks run for these docs from the rc.12 runtime
  evidence they reuse, and names the claims that remain untested.

### Changed
- **The workspace now uses `time` instead of unmaintained `chrono`
  ([#755](https://github.com/o3kio/chv/issues/755)).** `chrono::DateTime<Utc>`
  became `time::OffsetDateTime` (`Utc::now()` → `OffsetDateTime::now_utc()`),
  SQLite time mapping moved from sqlx's `chrono` feature to its `time` feature,
  and `cron 0.17` was replaced by `croner 5` with its `jiff` feature for the
  six-field backup schedules. The parser keeps `cron 0.17`'s Sunday-first
  weekday numbering (`1 = Sunday … 7 = Saturday`) and its "both restricted
  day fields must match" rule, so existing numeric weekday and
  day-of-month/day-of-week schedules do not shift. Inverted weekday ranges
  (`FRI-MON`, `7-1`) now wrap instead of being rejected; such schedules never
  ran under `cron 0.17`. Serialized timestamps and SQLite text remain
  RFC 3339: `time` emits `Z` and trims trailing fractional zeros where chrono
  emitted `+00:00` or fixed-width fractions, which denotes the same instant.
  `RUSTSEC-2026-0543` was removed from `deny.toml` and `.cargo/audit.toml`.

### Fixed
- **Legacy SQLite timestamp rows still decode after the `time` migration
  ([#755](https://github.com/o3kio/chv/issues/755)).** Rows written by chrono
  use a `+00:00` offset while new rows use `Z`; both are RFC 3339. A regression
  test proves the sqlx `time` decoder accepts the legacy spelling and that a
  newly bound instant round-trips to the same instant.
- **`install.sh --wipe` now removes the monitoring telemetry store
  ([#797](https://github.com/o3kio/chv/issues/797)).** `wipe_deployment()`
  regenerates the node identity but previously left
  `/var/lib/chv/monitoring/` (including `monitoring.db` rows keyed to the
  retired identity) in place, so a "clean" wipe kept telemetry that no
  consumer owned and counted it against the monitoring budget. The store is
  disposable telemetry, so the explicit wipe now deletes
  `${CHV_DATA_DIR}/monitoring` with the other disposable state
  (`cache`/`storage`) and removes the stale monitoring migration set with the
  control-plane migrations; no other `--wipe` semantics changed. Docs that
  claimed the monitoring DB survived a wipe were corrected.
- **Monitoring ingest and maintenance no longer collide on the SQLite write
  lock ([#796](https://github.com/o3kio/chv/issues/796)).** The node-batch
  ingest transaction, the maintenance pass, and the maintenance eviction loop
  now start with `BEGIN IMMEDIATE`, taking the write lock before their first
  read instead of upgrading a deferred snapshot. Concurrent 60 s ticks
  serialize instead of returning `SQLITE_BUSY` (5) /
  `SQLITE_BUSY_SNAPSHOT` (517), and a regression test holds a write transaction
  while both paths run to prove they complete. The eviction loop's size probe
  reads on its own transaction instead of borrowing a second pool connection,
  so it cannot wait on the lock it already holds.
- **S3 retention deletes now use `aws-sdk-s3`, removing `object_store` and its
  unmaintained `humantime` dependency
  ([#756](https://github.com/o3kio/chv/issues/756)).** The delete-only S3
  shipper keeps sigv4 signing, path-style requests (including the default AWS
  endpoint, matching `object_store`), leading/trailing-slash and duplicate
  separator normalization, and `S3 delete failed:` error mapping. Credentials
  come from explicit backup-destination config or
  `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`/`AWS_SESSION_TOKEN` only; a
  missing credential is a construction-time `Internal` error.
  `AWS_ENDPOINT_URL_S3`/`AWS_ENDPOINT` are still honored when no endpoint is
  configured. Object keys containing `.` or `..` segments are now rejected
  locally instead of being sent, because `object_store` used to
  percent-encode those segments and a literal `..` could be path-normalized
  by an intermediary onto a different object. The
  `RUSTSEC-2026-0542` advisory ignore was removed; the chrono advisory
  (`RUSTSEC-2026-0543`) was subsequently removed by the chrono → time
  migration (#755).

  **Operational change:** ambient network credential discovery is gone. The
  previous `object_store` backend honored `AWS_WEB_IDENTITY_TOKEN_FILE`/
  `AWS_ROLE_ARN` (EKS IRSA), `AWS_CONTAINER_CREDENTIALS_*` (ECS task roles),
  and EC2 IMDS, in addition to `~/.aws` profiles. Control planes that relied
  on those mechanisms must now supply an explicit key pair (backup
  destination config or the static `AWS_*` variables). This is deliberate:
  retention deletes are destructive, so they should not inherit unvetted
  host credentials. Backup deletions fail closed and retry while credentials
  are absent.

### Security
- **The advisory gate keeps its full dependency scope under cargo-deny
  0.22.** `deny.toml` now sets `advisories.unmaintained = "all"` explicitly;
  cargo-deny 0.22.0 changed the default to `workspace`, which stopped
  reporting the transitive `humantime` advisory (`RUSTSEC-2026-0542`) and made
  its documented ignore look stale, failing `cargo deny (advisories)` with
  `advisory-not-detected`. `sha2` is also un-yanked from `0.11.2` to `0.11.3`,
  which the same gate rejected with `error[yanked]` after the previous lockfile
  update. The `humantime` entry itself was later removed in #756 when the S3
  shipper moved to `aws-sdk-s3`.

## [0.4.0-rc.12] - 2026-12-03

> **Superseded 2026-12-04.** [#815](https://github.com/o3kio/chv/pull/815)
> (#797) and [#816](https://github.com/o3kio/chv/pull/816) (#796) landed on
> `main` after this cut, so rc.12's Stage C window closed on day 1 without
> qualification. rc.12 remains published and unrewritten; a new
> `v0.4.0-rc.13` is required.
>
> **Candidate superseding rc.11 before its field window completed.** On
> 2026-12-02, after rc.11's release preflight passed, crates.io yanked
> `pin-project-lite 0.2.18`, which `Cargo.lock` still pinned. Because the
> `security-deny` preflight checks out the tagged tree and runs
> `cargo deny check --warn unmaintained --all-features`, `v0.4.0` cannot be
> released from rc.11's product tree: the stable release would fail its own
> preflight ([#803](https://github.com/o3kio/chv/issues/803)). rc.12, cut and
> published on 2026-12-03, carries only the lockfile bump to the unyanked
> `0.2.19`; rc.11 stays published and is not rewritten. See the
> 2026-12-03 amendment in
> [`docs/plans/2026-11-05-v0.4.0-field-qualification.md`](docs/plans/2026-11-05-v0.4.0-field-qualification.md#amendment-2026-12-03--rc11-window-superseded-by-a-yanked-dependency-rc12-is-the-candidate).

### Fixed
- **`pin-project-lite` bumped from 0.2.18 to 0.2.19
  ([#803](https://github.com/o3kio/chv/issues/803)).** `pin-project-lite
  0.2.18` was yanked from crates.io on 2026-12-02, after rc.11's release
  preflight passed (release run 46924184747); `0.2.19` was published
  2026-12-02T16:29Z and is not yanked. `Cargo.lock` still pinned `0.2.18`, so
  the stable release's `cargo deny` preflight would fail on the rc.11 tree.
  This is the only product change in rc.12: no source, API, schema, or
  packaging change. `cargo check --workspace` passes, and the
  release-preflight policy `cargo deny check --warn unmaintained` reports
  `advisories ok, bans ok, licenses ok, sources ok` on this tree (verified);
  the chrono/humantime unmaintained warnings remain non-fatal.

### Field qualification
- **rc.11's Stage C window was superseded before completion.** The window
  opened on a clean rc.11 install at 2026-12-02T17:32:33Z and produced day-1
  evidence plus one automated day-2 health snapshot; no day-2 drills ran.
  Day 1: 10/10 #798 stop→start races left the overtaken stop
  `Stale`/`SUPERSEDED`, all six §6.4 drills completed, and the bounded
  workload finished with 0 failed operations. That evidence remains labelled
  rc.11 and is **not** transferred to rc.12. rc.11 stays published and is not
  rewritten.
- **rc.12 is published and its Stage C window opened on 2026-12-03.** The
  signed tag `v0.4.0-rc.12` (tag object
  `91956df50a72ee4349a4aa418592986fb43b4cd2` → merge commit
  `c4e588e4c9021d179d628480f852855a1ad644a7`, PR #805) published 15 assets at
  2026-12-03T11:17:04Z; both release signatures verify and the provenance
  attestation subject matches the tarball. The exact-tag real-KVM lane passed
  6/6 (`m4.3`–`m4.8`, run 47094630524) and the fresh-host lane passed 4/4
  (including the `v0.3.0` → rc.12 upgrade and the published rc.12 quick
  installer, run 47094636952). A clean `install.sh --wipe` from the published
  tarball (`install_rc=0`) opened the window at 2026-12-03T12:16:44Z; day 1
  reproduced the #798 fix (10/10), all six §6.4 drills, the agent-restart
  probes, and the bounded workload, with 0 failed operations. rc.12 was **not
  qualified**: the window closed on day 1 (2026-12-04) when #815/#816 landed
  on `main`, no later day is claimed, and `v0.4.0` remains untagged pending a
  completed rc.13 window and the second-custodian key recovery. rc.12 replaced
  the install pin that pointed at rc.11; rc.11 remains published and
  unrewritten. The GitHub release record
  was initially created with the pre-release flag unset; that metadata was
  corrected on 2026-12-03T13:14Z (tag object, 15 assets, signatures,
  provenance and `published_at` unchanged, `releases/latest` back to
  `v0.3.0`). Record:
  [`release-prerelease-correction.txt`](docs/evidence/production-readiness/v0.4.0/field-qualification/artifacts/11-rc12-window-open/release-prerelease-correction.txt).
  Evidence:
  [`01-deployment.md`](docs/evidence/production-readiness/v0.4.0/field-qualification/01-deployment.md),
  [`02-operations-log.md`](docs/evidence/production-readiness/v0.4.0/field-qualification/02-operations-log.md),
  and
  [`artifacts/11-rc12-window-open/`](docs/evidence/production-readiness/v0.4.0/field-qualification/artifacts/11-rc12-window-open/).

## [0.4.0-rc.11] - 2026-12-02

> **Candidate superseding rc.10 after the Stage C window was terminated on
> day 2.** rc.10 stays published and is not rewritten. This section describes
> the fix; the post-publication qualification results are recorded under
> “Field qualification” below. See the 2026-12-02 amendment in
> [`docs/plans/2026-11-05-v0.4.0-field-qualification.md`](docs/plans/2026-11-05-v0.4.0-field-qualification.md).

### Fixed
- **A retried lifecycle operation can no longer replay an overtaken intent
  ([#798](https://github.com/o3kio/chv/issues/798)).** On the rc.10 field
  deployment a `stop` and a `start` accepted 31 ms apart left the VM stopped
  while the control plane reported it `Running`, with both operations recorded
  `Succeeded`. The start's dispatch won the agent's resource-version race; the
  stop's first dispatch failed `stale resource version` and its +10 s retry
  applied the *superseded* stop after the newer start. Nothing reconciled
  desired (`Running`) with observed (`Stopped`), so it did not self-heal.
  The orchestrator now resolves lifecycle ordering before dispatch: a claimed
  VM lifecycle operation (`StartVm`, `StopVm`, `ForceStopVm`, `RebootVm`,
  `DeleteVm`, `PauseVm`, `ResumeVm`, `PowerButtonVm` — the eight VM
  power-lifecycle verbs) whose acceptance generation has been
  overtaken by a newer accepted mutation for the same VM is marked `Stale`
  with `SUPERSEDED` and is neither dispatched nor retried; the newer intent
  stands. The check runs on the normal and retry claim paths and fails closed
  (an unresolvable ordering question is not dispatched). A `Failed` newer row
  supersedes only when its desired-state write landed, so a failure before the
  intent write cannot strand the older row. Regression tests cover the day-2
  stop/start shape, a real `tick()` retry claim, `Failed` intent-write
  ordering, delete ordering, pause/resume/power-button ordering, NULL
  generations, and non-lifecycle rows.

### Field qualification
- **rc.11 was published and its Stage C window reopened on 2026-12-02.** The
  exact-tag real-KVM lane passed 6/6
  ([run 46926725214](https://github.com/o3kio/chv/actions/runs/46926725214),
  including the LVM leg) and the post-publication fresh-host lane passed 4/4
  ([run 46930469872](https://github.com/o3kio/chv/actions/runs/46930469872)).
  A clean install on `field-host-1` opened the 21–30 day field window at
  2026-12-02T17:32:33Z. The #798 fix was verified live on that deployment:
  10/10 stop→start races left the overtaken stop `Stale`/`SUPERSEDED`, the
  newer start `Succeeded`, and the guest Running; all six §6.4 drills and a
  bounded create/start/stop/restart/policy/delete workload completed with 0
  failed operations. The window was superseded before completion on
  2026-12-03 ([#803](https://github.com/o3kio/chv/issues/803); see the rc.12
  section) and no completion result is claimed; `v0.4.0` remains untagged.
  Evidence:
  [`01-deployment.md`](docs/evidence/production-readiness/v0.4.0/field-qualification/01-deployment.md)
  and
  [`02-operations-log.md`](docs/evidence/production-readiness/v0.4.0/field-qualification/02-operations-log.md).
- **The rc.10 Stage C window was terminated on 2026-12-02** under plan
  §6.9/§6.10 by #798. The day-1/day-2 captures remain evidence of the
  disqualifying defect and are not transferred to rc.11; the 21-day clock
  restarts on the clean rc.11 install. Filed alongside the disqualifying
  finding: monitoring ingest/maintenance SQLite contention
  ([#796](https://github.com/o3kio/chv/issues/796)), `install.sh --wipe`
  retaining `/var/lib/chv/monitoring/`
  ([#797](https://github.com/o3kio/chv/issues/797)), and `/overview` reporting
  `vms_running: 0` on core-managed nodes
  ([#799](https://github.com/o3kio/chv/issues/799)). None of the three changes
  lifecycle authority.

## [0.4.0-rc.10] - 2026-12-01

> **Candidate superseding rc.9 as the stable base.** The rc.9 §6.4 pre-window
> drill disqualified rc.9: the documented fresh-host `install.sh` with seeding
> enabled created the default network and then aborted at the rc.6 B3
> single-owner gateway gate, because the gate ran before any VM attach could
> materialize the network. rc.9 stays published and is not rewritten. This
> section claims the installer fix and the first signed release. After
> publication, rc.10's exact-tag real-KVM lane passed 6/6
> ([run 46612877066](https://github.com/o3kio/chv/actions/runs/46612877066)),
> its post-publication fresh-host lane passed 4/4
> ([run 46622413438](https://github.com/o3kio/chv/actions/runs/46622413438)),
> and its §6.4 pre-window drills passed on `field-host-1` on 2026-12-01. The
> Stage C 21–30 day field window opened on 2026-12-01 (clean rc.10 install and
> day-1 baseline in
> [`01-deployment.md`](docs/evidence/production-readiness/v0.4.0/field-qualification/01-deployment.md))
> and was terminated on 2026-12-02 by the superseded-lifecycle-operation defect
> ([#798](https://github.com/o3kio/chv/issues/798)); it is not complete and no
> field-window result is claimed.
> See the
> [field profile](docs/evidence/production-readiness/v0.4.0/field-qualification/00-profile-and-host.md).

### Fixed
- **Fresh-host `install.sh` no longer aborts on the seeded default network.**
  A BFF-created network is fleet-wide (`networks.node_id IS NULL`) and chv-nwd
  builds `br-<id>` and assigns the gateway when a VM attaches (the agent
  ensures the topology on VM spec dispatch) or when the agent replays
  VM-attached topologies at startup. The rc.6 B3 single-owner gate ran
  immediately after `POST /v1/networks/create` and polled for 60 s, so a fresh
  seeding install could never find an owner and exited 1 with
  `found 0 (none)` before its own `dev-vm-1` create. The gate now runs after
  that attach, and its ordering is pinned by
  `tests/test_cellhv_core_packaging.py`. The post-attach gate allows 300 s
  because `POST /v1/vms/create` only commits an accepted operation (the
  orchestrator dispatches on a tick with bounded retries) and the agent seeds
  the 10 GB volume before it ensures the NIC; a slow edge disk can take
  minutes.
- **Seeding failures now fail the install instead of warning and skipping.**
  Every precondition in `seed_dev_resources` (control-plane health, the
  bootstrap admin password file, login, token extraction, default-network
  create, base image, `TenantReady`, test-VM create) used to `warn` and
  `return`, so a host could exit 0 with no default network or with a network
  nothing serves. They now exit non-zero with the cause. The
  `net_id="default"` fallback is gone as well: it made `/v1/vms/create` take
  the implicit-network branch and build a node-scoped `network-default` on the
  legacy `chvbr0` bridge (with the built-in CIDR, not the configured one),
  which either failed the gateway gate with a misleading message or passed it
  when the CIDRs coincided.
- The seed path had no automated coverage (every install lane sets
  `INSTALL_CHV_NO_SEED=1`), which is how the mis-order survived rc.7–rc.9.

### Release engineering
- **First signed release.** rc.10 published on 2026-12-01 with
  `require_signing=1` and the new CHV release GPG key
  (`0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`). `SHA256SUMS.sig` and
  `chv-0.4.0-rc.10-linux-amd64.tar.gz.sha256.sig` are attached and verify
  against `docs/release/CHV-RELEASE-KEY.asc`; this is the run that proves
  field-plan decision D6. The private key is stored only as
  `rc`/`production` environment secrets. Cosign and package-repository signing
  remain unconfigured.

## [0.4.0-rc.9] - 2026-11-30

> **Stable base under the 2026-11-29 amendment.** `main` advanced 25 commits /
> 371 files past the `v0.4.0-rc.8` cut (115 product paths, 223 UI), so rc.8 no
> longer contains the tree a stable tag would publish. This candidate
> supersedes it as the base for `v0.4.0`; rc.8 stays published and is not
> rewritten. Its own exact-tag real-KVM lane, post-publication fresh-host
> lane, and §6.4 pre-window drills run after publication — this section does
> not claim they passed. See the 2026-11-29 amendment in
> [`docs/plans/2026-11-05-v0.4.0-field-qualification.md`](docs/plans/2026-11-05-v0.4.0-field-qualification.md#amendment-2026-11-29--rc8-is-no-longer-the-stable-base-cut-rc9-from-main).

### Release engineering
- **Final-RC drift gate enforced on stable tags (`scripts/check-rc-drift.sh`).**
  The documented stable gate allows only `docs/**` and `CHANGELOG.md` between
  the final release candidate and the stable tag, so the published artifact
  carries exactly the product code the RC lanes, post-publication lane, and
  field drills exercised. The new script reports the delta, has a `--strict`
  mode, and `--require-base` refuses a stable tag that has no `rc.N`
  predecessor. `release.yml` runs it in the build job with
  `--base-prefix v<VERSION> --require-base --strict` before packaging, so a
  drifted tree fails the release instead of shipping unqualified code (the gate
  runs from the tagged tree, so the stable-prep commit itself is reviewed —
  see the trust-boundary note in `docs/release/release-process.md`).
  `make check-rc-drift` runs the same check locally. Unit tests build
  throwaway git repos (`tests/test_check_rc_drift.py`) and run in CI, and they
  also reject duplicate keys in the workflow YAML (a repeated `with:` block
  once hid a checkout `ref:`); CI installs PyYAML so that guard cannot
  silently skip. A stable tag whose tree has no `scripts/check-rc-drift.sh`
  (any tag cut before the gate, or a stable-prep commit that deletes it) fails
  with an actionable error instead of publishing ungated. See
  `docs/release/release-process.md` ("Promote RC to stable") and
  `docs/plans/2026-11-05-v0.4.0-field-qualification.md` §7.
- **Release builds check out the tag they release.** Every `release.yml` job
  now checks out `inputs.version || github.ref`, and the build job asserts
  that `HEAD` is the tag commit. Previously a `workflow_dispatch` run that
  named a version still checked out — and built, packaged, and published —
  the dispatch branch (normally `main`), so the drift gate could bless a tag
  whose artifacts came from a different tree. The called `ci.yml` quality
  gate takes the same `ref`, so the checks and the artifacts describe one
  commit.
- **`v0.4.0-rc.9` is required as the stable base.** `v0.4.0-rc.8` was
  published on 2026-11-06 as the then-final candidate, but `main` has since
  advanced 25 commits / 371 files (115 product paths, 223 UI paths) with no
  rc lane behind it — #706 audit-outbox adoption, #776 audit fixes, the
  Tailwind 3→4 move, and dependency majors. Tagging stable from
  rc.8 would publish code no lane or field day exercised; tagging stable from
  `main` without an RC would fail the drift gate. The field-qualification
  plan records the delta and the rc.9 requirement, and the release and status
  documents (`README.md`, `docs/DEPLOYMENT.md`,
  `docs/DEPLOYMENT-ARCHITECTURE.md`, `docs/PACKAGING.md`,
  `docs/release/release-engineering-plan.md`,
  `PHASED_IMPLEMENTATION_PLAN.md`, `docs/GAP_ANALYSIS.md`,
  `docs/production-readiness-report.md`) were reconciled where they carry
  release-state claims (rc.8 is the newest published candidate; rc.9 is the
  required stable base; package and unit inventories match the tree). The rc.8
  release notes and support matrix now carry a "superseded as the stable base"
  banner, and the field-qualification evidence profile records the rc.9 re-pin
  as a dated addendum.
- **Dependency-update labels exist in the repository.** `.github/dependabot.yml`
  named `dependencies`, `cargo`, `npm`, and `github-actions`, but none of those
  labels existed, so GitHub silently dropped them and every Dependabot PR
  arrived unlabeled. The labels are created and the configuration's comment
  now states the requirement; team reviewers stay disabled until the org teams
  in `docs/governance/CODEOWNERS_TEAMS.md` exist.

### Security
- **`chv-agent` metrics fall back to loopback when `metrics_bind` is unset.**
  A config that omitted the key bound the Prometheus endpoint on
  `0.0.0.0:9100` (all interfaces) — the packaged and installer configs set
  `127.0.0.1:9901` explicitly, so only hand-written configs were affected,
  which is exactly where a silent public bind is most dangerous. The fallback
  is now `127.0.0.1:9100` (port unchanged, so scrape targets do not move),
  emits a warning naming the resolved bind, and is pinned by a unit test.
  Explicit values are still honored verbatim.
- **`url` bumped to 2.5.9 (RUSTSEC-2026-0592, #769).** The 2.5.8 pin was
  vulnerable to a stack overflow in `Url::origin()` on nested `blob:` URLs;
  the daily `cargo audit` gate had been red since 2026-11-23 and blocked the
  release preflight.
- **`deny.toml` now mirrors `.cargo/audit.toml` for the two unmaintained
  advisories (#755/#756).** `RUSTSEC-2026-0543` (chrono) and
  `RUSTSEC-2026-0542` (humantime) carry the same (a)/(b)/(c) migration
  rationale in both files, so `cargo deny check advisories` and `cargo audit`
  agree instead of the deny gate failing on an exception the audit gate
  already documents.

### Changed
- **Container image builds again; the compose stacks stay explicitly
  unsupported.** `Dockerfile` pinned `rust:1.83` against the repo's 1.98.1
  toolchain, installed neither `protoc` (required by `tonic-prost-build`) nor
  `cmake` (`aws-lc-sys`), never copied `VERSION` (so every binary reported
  `unknown`), depended on a `chv-stord` group it never created, and shipped no
  Cloud Hypervisor at all. It now pins the builder, adds the real build inputs,
  carries `cloud-hypervisor`/`ch-remote` at the qualified v53.0 pin with
  digest verification, and uses the qualified ownership contract
  (`chv:chv-stord` 0770 storage). `docker-compose.yml` gains an explicit
  LEGACY/DEV-ONLY banner, the agent's `control_plane_addr` is `https`, and the
  `command: >` heredoc folding that collapsed every generated TOML into one
  invalid line is fixed. Neither stack provisions TLS or a bootstrap token, so
  neither runs end-to-end; that is documented rather than papered over.
- **stord surfaces unsupported Ceph/iSCSI volume destroy at startup
  (#522/DP3).** `CephRbdBackend` and `IscsiBackend` implement the
  open/attach/resize/snapshot surface but deliberately refuse
  `StorageBackend::destroy` with `InvalidArgument` (a silent no-op would
  tombstone the volume row and reclaim nothing). That refusal remains
  unchanged; the gap was that it was invisible until an operator tried
  to delete a VM or volume. `cmd/chv-stord` now emits a prominent
  `warn!` at startup when `backend_type` is `ceph` or `iscsi`, naming
  the backend, stating that delete will fail, and pointing at
  out-of-band reclaim (`rbd rm`, array-side LUN unmap) after ownership
  is confirmed. `docs/OPERATIONS.md` gains a "Ceph RBD and iSCSI Volume
  Deletion (Unsupported)" section with the check command and safe
  reclaim procedure. No behavior change to any supported path and no
  claim that these backends reclaim storage; see the new unit test
  pinning the warning/absence for local and LVM.
- **A missing `authority_mode` now defaults to `core-managed` (fail-closed).**
  `AgentAuthorityMode` previously serde-defaulted to `legacy`, whose network
  reconcile path intentionally swallows firewall/NAT/DHCP/DNS apply failures
  (design §6). A config that omitted the key therefore silently selected the
  fail-open mutation surface even though every shipped configuration selects
  `core-managed`. `legacy` remains available as an explicit opt-in and is
  unchanged. `InventoryReporter::new` now follows the same default.
- **gRPC volume snapshot-family transitions adopt the audit outbox (#706
  half 1, PR 4).** `SnapshotVolume`, `RestoreVolume`, and
  `DeleteVolumeSnapshot` now commit their audit row with the **intent
  write** (`set_volume_snapshot`: `snapshot_op =
  create`/`restore`/`delete` plus `snapshot_name`); the adapter mints a
  server-side `outbox_id`/`audit_id` ticket and `finish_audited` performs
  the same check-or-insert as every other adopted path. The store method
  takes an optional outbox row: `None` is byte-identical to the previous
  autocommit statement, while `Some` runs `BEGIN IMMEDIATE` → intent
  upsert (whose zero-rows conflict arm runs the `'Deleting'`-tombstone
  check on the **same connection** and fails the transaction) → outbox
  INSERT → commit. The tombstone helper gained a
  connection-taking form because the pool-level helper would acquire a
  *second* connection while the first still holds the `BEGIN IMMEDIATE`
  write lock. That costs a connection per in-flight adopted mutation —
  the shipped configs allow four, so concurrent mutations can stall
  waiting for one — and on SQLite's shared-cache in-memory test database
  the second connection's read blocks on the held write lock. Running the
  check on the held connection needs no extra connection and observes
  exactly the row state the patch saw. The coupling is
  deliberately intent-anchored, not journal-anchored: a crash after the
  earlier `operations` INSERT but before the intent would otherwise leave
  a false `success` row for a snapshot operation that never applied.
  **Residual window
  (disclosed, not closed):** the operation row and `OperationStarted`
  event are earlier, separate commits — a crash between them and the
  intent leaves no state change and no row; a non-crash conflict after
  the journal (a `Deleting` tombstone) writes exactly one direct failed
  row (409, gRPC `ALREADY_EXISTS`), no outbox row, and leaves the volume
  row unchanged; a crash after the intent commit but before the
  operation-status update leaves the applied intent plus a `success` row
  and a possibly stale operation status. Adoption is per-RPC: the BFF
  twin routes `POST /v1/volumes/snapshot` (`volume.snapshot`),
  `/v1/volumes/restore-snapshot` (`volume.restore_snapshot`), and
  `/v1/volumes/delete-snapshot` (`volume.delete_snapshot`) call the same
  three service methods in-process without a ticket and stay post-hoc,
  as does `CloneVolume`; there is no global lifecycle-closure claim.
  Verification is deterministic (per-RPC applied `snapshot_op`/
  `snapshot_name` read-back seeded with a different value, one
  dispatched row reusing the pre-minted `audit_id` with a no-op second
  pass, tombstone refusal, crash replay, the post-commit patch path,
  oversized-payload rollback, unadopted parity) plus store-level
  intent/enqueue atomicity and deferred-FK commit-failure tests; no
  `SIGKILL` end-to-end test is claimed. See
  `docs/specs/component/audit-log.md` and
  `docs/runbooks/audit-outbox.md`.
- **gRPC node-lifecycle transitions adopt the audit outbox (#706 half 1,
  PR 3c).** `PauseNodeScheduling`, `ResumeNodeScheduling`, `DrainNode`,
  `EnterMaintenance`, and `ExitMaintenance` now commit their audit row
  with the **intent write** (`set_scheduling_paused`,
  `set_drain_intent`, `set_state_preserving_policy`): the adapter mints
  a server-side `outbox_id`/`audit_id` ticket and `finish_audited`
  performs the same check-or-insert as every other adopted path. The
  coupling is deliberately intent-anchored, not journal-anchored: the
  privileged state change and its evidence share one commit, so a state
  change cannot commit without a row and a row cannot claim a state
  change that did not commit. Journal-anchoring (coupling the
  `operations` INSERT instead) was rejected because a crash after that
  commit but before the intent would leave a false `success` row for a
  scheduling change that never happened. **Residual window
  (disclosed, not closed):** the operation row and `OperationStarted`
  event are earlier, separate commits — a crash between them and the
  intent leaves no state change and no row; a crash after the intent
  commit but before the operation-status update leaves the applied state
  plus a `success` row and a possibly stale operation status; an intent
  failure keeps the existing `Failed` journal and writes exactly one
  direct failed row (no outbox row). The rest of the lifecycle surface,
  including `StartVm`, stays post-hoc — this is per-RPC adoption, not a
  global closure claim. The BFF's `POST /v1/nodes/mutate` performs the
  same five transitions in-process without a ticket and also stays
  post-hoc. Verification is deterministic (per-RPC dispatched row
  reusing the pre-minted `audit_id` with a no-op second pass,
  intent-failure journal preservation, crash replay, the
  post-commit patch path, oversized-payload rollback) plus store-level
  intent/enqueue atomicity and deferred-FK commit-failure tests; no
  `SIGKILL` end-to-end test is claimed. The shared
  `set_state_preserving_policy` adopted branch also moved from a deferred
  `begin()` to `BEGIN IMMEDIATE`, so `ApplyNodeDesiredState` (PR 3b) now
  runs its single-statement mutation plus the outbox INSERT in
  `BEGIN IMMEDIATE` too — identical atomicity and no lock-ordering
  change. The other PR 3a/3b adopted methods still open a deferred
  `begin()` (same atomicity, busier first statement under contention);
  `BEGIN IMMEDIATE` is the discipline of the BFF outbox paths converted
  for #706 (all but `vms/import`, which keeps its pre-existing
  transaction) and these intent methods, not a repo-wide rule. See
  `docs/specs/component/audit-log.md` and
  `docs/runbooks/audit-outbox.md`.
- **gRPC reconcile mutations adopt the audit outbox (#706 half 1, PR 3b).**
  The five `ReconcileService` RPCs now commit their audit row with the
  desired-state write: the adapter mints a server-side
  `outbox_id`/`audit_id` ticket and `finish_audited` performs the same
  check-or-insert as every other adopted path. `ApplyNodeDesiredState`
  couples `set_state_preserving_policy`, the three
  `Apply{Vm,Volume,Network}DesiredState` RPCs couple their existing
  desired-state upsert transaction (a stale generation or a `Deleting`
  tombstone rolls both back), and `AcknowledgeDesiredStateVersion`
  couples the observed-state acknowledgement (a missing observed-state
  row enqueues neither). The store methods take an optional outbox row;
  the upserts already held a transaction, while the node state patch and
  the four observed-state acknowledgements gain a transaction around the
  mutation statement plus the outbox INSERT. **Residual window (per-write, not
  per-RPC):** the convergence event append that follows each apply
  (and, for the acknowledgement, the operation-status update) is a
  separate commit — a crash in between keeps the state change and its
  evidence but loses the journal row, and a late journal failure patches
  the already-durable audit row to `failed`. The reconcile surface has
  no read-shaped or agent-fan-out RPC, so all five RPCs are adopted; the
  gRPC lifecycle surface stayed post-hoc until PR 3c (above), which
  adopts its five node transitions — the rest of that surface stays
  post-hoc. Verification is deterministic (one dispatched row per adopted
  RPC with a no-op second pass, stale generation and missing
  observed-state rollbacks with one direct failed row and no outbox row,
  crash replay, the post-commit patch path, unadopted shape,
  oversized-payload rollback) plus a store-level upsert/enqueue atomicity
  test; no `SIGKILL` end-to-end test is claimed. See
  `docs/specs/component/audit-log.md` and
  `docs/runbooks/audit-outbox.md`.
- **gRPC enrollment mutations adopt the audit outbox (#706 half 1, PR 3a).**
  `EnrollNode`, `RotateNodeCertificate`, and `ReportBootstrapResult` now
  commit their audit row inside the mutation's transaction: the adapter
  mints a server-side `outbox_id`/`audit_id` ticket, hands the outbox row
  to the service, and `finish_audited` performs the same check-or-insert
  as the BFF middleware (a committed row suppresses the direct insert and
  `finalize_pending` patches a non-success outcome; a missing row keeps
  the direct post-hoc insert). The adopted store methods take an optional
  outbox row and open a transaction only when one is present; the
  rotation compare-and-swap, bootstrap-result upsert, version-history
  append, and fabric-identity registration enqueue inside it. The crash
  window (mutation's final commit lands, process dies before the audit
  insert) closes for these three RPCs. `EnrollNode` remains
  multi-statement: its one-time token consumption plus the node/inventory
  rows commit earlier, so a crash mid-sequence can still leave a
  partially applied enrollment with no outbox row — a disclosed residual
  risk, not a covered case. The gRPC lifecycle surface keeps the direct
  post-hoc path at this point (PR 3b adds reconcile, PR 3c the node
  transitions). Verification
  is deterministic (one
  dispatched row per adopted RPC, failed/denied direct row with no outbox
  row, crash replay, unadopted lifecycle RPC, oversized-payload rollback);
  no `SIGKILL` end-to-end test is claimed. See
  `docs/specs/component/audit-log.md` and
  `docs/runbooks/audit-outbox.md`.
- **BFF privileged mutations adopt the audit outbox (#706 half 1, PR 2).**
  The middleware now mints a server-side `outbox_id`/`audit_id` ticket per
  audited request and, after the handler returns, performs check-or-insert
  against `audit_outbox`: a committed outbox row suppresses the direct
  `audit_log` insert (and `finalize_pending` patches the outcome when the
  final status is not 2xx/3xx), while an absent row keeps today's direct
  insert. Adopted routes are the pure-DB, single-transaction BFF
  mutations: `users` create/update/delete, `tokens` create/revoke,
  `networks` create/update/delete, and the final transaction of
  `vms/import`. The crash window (mutation commits, process dies before
  the audit row) closes for exactly these routes; vm/volume deletes,
  filesystem/agent-RPC handlers, and the whole gRPC surface keep the
  direct post-hoc path until later PRs. Wrapping the formerly autocommit
  `users`/`tokens` statements in a `BEGIN IMMEDIATE` transaction is a
  disclosed lock-scope change (one extra INSERT under the same write
  lock, no new lock ordering). Adopted enqueues **fail closed** on the
  store's 16 KiB payload cap: an oversized actor is never truncated — the
  mutation transaction rolls back and the failed attempt is recorded once
  on the direct path. To keep that path unreachable for API-created users,
  `POST /v1/users/create` now rejects usernames longer than 256
  characters with the existing 400 `BAD_REQUEST` shape (never truncated);
  usernames that already exceed the bound out-of-band remain a disclosed
  residual risk. The new `users`/`tokens` transactions use
  `BEGIN IMMEDIATE` (the write-serializing discipline these paths use),
  and the crash-window evidence is deterministic integration tests — the
  design's `SIGKILL` end-to-end test is a follow-up, not claimed. See
  `docs/specs/component/audit-log.md` and
  `docs/runbooks/audit-outbox.md`.

### Added
- **Transactional audit-outbox plumbing (#706 half 1).** Migration `0071`
  adds an `audit_outbox` table, `chv-controlplane-store` gains
  `enqueue_on_tx` plus `AuditOutboxRepository` (claim-with-lease, atomic
  insert-and-mark `complete`, infinite retry, bounded pruning), and
  `chv-controlplane` mounts a bounded dispatcher (128 rows/pass, 1 s
  default cadence, 60 s lease, 1 s→60 s backoff, metrics
  `chv_audit_outbox_pending`, `_oldest_pending_ms`, `_dispatched_total`,
  `_dispatch_failures_total`). `[audit]` gains
  `outbox_dispatch_interval_secs` (default 1) and
  `outbox_retention_days` (default 7, validated 1..=365).
  The plumbing itself changes no request behavior; adoption lands in
  PR 2 (BFF, above) and PR 3a/3b/3c/4 (gRPC). See
  `docs/specs/component/audit-log.md` and
  `docs/runbooks/audit-outbox.md`.

### Security
- **mTLS interceptor denials are now durably audited (#706).** A
  missing/unparseable client certificate, an unusable certificate serial, or
  a revoked serial rejected by the steady-state `PeerIdentityInterceptor`
  now writes an anonymous `audit_log` row (`action=interceptor_denied`,
  `method=gRPC`, `path=<gRPC service>`, `outcome=denied`,
  `status_code=401`, with
  the reason in `metadata` — plus the certificate serial for revoked-serial
  rows only, never certificate material).
  Rejections move through a bounded channel to an off-path writer; a full or
  closed channel (and backlog beyond the 64-event shutdown drain) increments
  `chv_grpc_denial_audit_dropped_total`, and identical
  `(service, reason, peer)` rows are deduped for 60 seconds into
  `chv_grpc_denial_audit_suppressed_total`. Server-side tonic does not expose
  the RPC method, so rows carry the service as `path`; method-level fidelity
  and the crash window for not-yet-adopted mutation sites (mutation commits
  before its audit row) remains open under #706.
- **RustSec advisories cleared from the dependency graph.** `rusqlite`
  0.32→0.41 and `sqlx` 0.8→0.9.1 now share a single
  `libsqlite3-sys` 0.39.1 (bundled SQLite 3.54.1), removing
  RUSTSEC-2026-0459 (CVE-2026-119375). `quinn-proto` 0.11.18→0.11.19
  clears RUSTSEC-2026-0523/-0524, `quinn-udp` 0.5.14→0.5.16 clears
  RUSTSEC-2026-0538, and `rustix` 1.1.4→1.1.6 clears
  RUSTSEC-2026-0486 (xattr). The sqlx 0.9 migration required the
  removed `runtime-tokio-rustls` feature to be split into
  `runtime-tokio` + `tls-rustls-ring`, dynamic SQL call sites to be
  wrapped in `sqlx::AssertSqlSafe` (the new injection-audit gate), and
  the monitoring migrator to adopt `Migrator::with_migrations` /
  `SqlSafeStr`. The two remaining upstream-unmaintained crates
  (`chrono`, `humantime`) are acknowledged in `.cargo/audit.toml` with
  rationale and tracking issues #755/#756; the stale `rsa` ignore is
  removed because `sqlx-mysql` 0.9 made its `rsa` dependency
  feature-gated, so `rsa` left the lockfile (the crate itself is still
  pulled, just without that dependency).

### Changed
- **YAML boolean parsing follows the YAML 1.2 core schema exactly**
  (`serde-saphyr` 2.1). Only `true`/`True`/`TRUE` and `false`/`False`/
  `FALSE` are booleans; a mixed-case typo such as `enabled: tRuE` is now a
  validation error instead of being silently coerced to `true`. YAML 1.1
  spellings (`n`, `yes`, `on`) stay strings, as before.
- **Fabric provider crates bumped to v0.2.0.** `fabric-plan`,
  `fabric-linux`, and `fabric-conformance` move together from the v0.1.5
  tag to v0.2.0 (the coordinated bump replaces the per-crate Dependabot
  PRs #744/#747, each of which left duplicate provider versions in
  `Cargo.lock`). Two dataplane fixes are included: stale learned unicast
  FDB rows are withdrawn when a peer leaves a Realm (v0.2.0), and the
  HER-shrink path uses a device-filtered `bridge fdb show` parse so stale
  flood entries are actually removed (v0.1.6). Plan and journal formats
  are unchanged — no persisted-state migration.
- **WebUI build stack moved to Tailwind CSS 4.** The PostCSS plugin is
  replaced by `@tailwindcss/vite`, the three `@tailwind` directives become
  a single `@import 'tailwindcss'`, and the JS config's theme moved into
  an `@theme` block in `ui/src/app.css` (v4 removed `tailwind.config.cjs`
  auto-detection). Utilities keep their v3 values: the app's own design
  tokens that collide with a v4 theme namespace (`--text-*`, `--font-*`,
  `--shadow-sm|md|lg`, the warm `neutral` palette) are now prefixed
  `--chv-`, while `--color-*` stays intentionally wired to the utilities
  from the old config, and neutral arbitrary values that the codemod
  rewrote into named utilities were restored to the CHV palette. The
  upgrade codemod rewrote arbitrary-value utilities (`bg-[var(--x)]` →
  `bg-(--x)`, size hints) and the renumbered radius/shadow scales; a
  base-layer border-color override preserves v3's gray default. Two
  intentional visual deltas: opacity modifiers that were dead in v3
  (`bg-primary/15`, …) now render, and v4 raises the browser floor to
  cascade-layers/`oklch` capability. Also drops the unused `postcss`
  devDependency and deletes 17 stray captured `svelte-check` logs that
  v4's automatic source detection would otherwise scan.

### Fixed
- **The documented install path now works end to end.** Four independent
  defects made the advertised quick start fail: `get.cellhv.com` does not
  resolve (NXDOMAIN); `| sh -` is dash, which rejects `set -o pipefail`;
  `${BASH_SOURCE[0]}` tripped `set -u` under `bash -s`; and both scripts
  defaulted to `kubedoio/chv`, which now returns HTTP 301 while
  `quick-install.sh`'s API helper did not follow redirects. Docs, pages and
  scripts now use the raw-URL `bash -s` form against `o3kio/chv`, and the API
  helper passes `-L`. Separately: `install_cloud_hypervisor` accepted *any*
  preinstalled binary and returned, so a host with v43.0.0 silently ran the
  version the #448 campaign moved away from — it now gates on major.minor
  against the v53.0 pin, replaces a mismatch with the digest-verified binary,
  and offers `INSTALL_CHV_ALLOW_VMM_MISMATCH=1` as an explicit off-pin escape.
  `download_firmware` was commented out of the main flow, so a clean host had
  no `/var/lib/chv/hypervisor-fw` and firmware-booting VMs failed with
  `firmware not found`; the download is restored with `/root/CLOUDHV.fd` as a
  local override. Version resolution no longer pins `0.3.0` silently on an API
  failure. Capability docs were corrected alongside: `GAP_ANALYSIS.md` no
  longer claims zero gaps (backup has no engine, multi-host is architecturally
  blocked, Volvisor has no code), the stale production-readiness report is
  marked superseded, and single-host is recorded as the declared posture
  pending ratification of decision D1.
- **nwd service exposures now survive restart/reboot (durable journal +
  gated replay).** Service exposures were in-memory only, so an nwd restart
  or host reboot dropped published ports/DNAT for running VMs even though
  the guest stayed up. Applied exposures are now journaled under
  `/var/lib/chv/nwd/exposures/<network_id>.json` after the nft rules install.
  A withdrawal removes only its own record and every later expose merges the
  in-memory set into the existing journal rather than replacing it, so a
  record skipped by replay (kept on disk for retry) is never silently dropped.
  The whole entry is cleared together with the
  topology/policy journals on a network delete (a failed journal unlink fails
  the delete closed). Startup replay re-installs each journaled exposure
  idempotently, but only when its network's bridge-only topology was actually
  recovered: stale entries for deleted networks and fabric-backed networks
  (whose overlay is not recovered here) are skipped with a loud warn/metric
  instead of creating orphan nft tables with live DNAT. The journal entry is
  deliberately kept on a skip so a transient recovery failure retries next
  start. Crash windows are accepted and documented: a crash after nft install
  but before the journal write loses the exposure until re-declared; a crash
  after nft delete but before the journal write can resurrect a withdrawn
  exposure ON the next restart, where it persists until it is withdrawn again
  (or its network is deleted). Journal entries now require every field on
  decode, so a truncated entry fails loudly instead of replaying `dport 0`.
- **Snapshot create failure and delete no longer leave zombie rows/artifacts.**
  A definitely-rejected snapshot dispatch (not-found, bad-request, conflict, or
  auth) rolls back the `creating` row (nothing reaps it, so it would look
  in-flight forever). An ambiguous dispatch failure (for example a timeout
  after the control plane accepted the request) keeps the row but marks it
  `failed`, so an artifact the agent may still materialize stays discoverable
  for cleanup instead of being orphaned. Delete removes the backing artifact
  before the row and keeps the row when removal fails; a corrupt stored path
  (including `..`, paths outside `<root>/vms/<vm_id>/snapshots`, and any
  symlinked ancestor from the artifact up through `<root>/vms/<vm_id>`) is
  rejected as a server error (`500`) and keeps the row, rather than a silent
  `Ok` or a misleading client `400`, so an artifact cannot leak invisibly and
  the corrupt row stays visible/retryable. A missing artifact remains
  success, and a final-component symlink is unlinked rather than followed.
- **Backup execute/run endpoints now return 501 (API contract change).**
  `POST /v1/backups/execute` and the backup run-now API return
  `501 NOT_IMPLEMENTED` (with the hard-fence reason) instead of pretending to
  dispatch a job. CHV has no tenant-data backup execution engine; the explicit
  refusal is the honest contract.
- **Cluster CPU/memory percentages are computed from real running-VM data.**
  The fleet utilization values are no longer constants: CPU and memory come
  from the latest sample per VM, restricted to VMs observed `Running` with a
  known health value, using one shared `vm_metrics` scan. `storage_percent`
  remains a real provisioned-capacity/allocation ratio over enrolled node
  disk capacity (it can exceed 100% under overcommit and is documented as an
  allocation ratio, not live usage). NULL/zero still reports 0.
- **Poisoned process locks are recovered instead of wedging the service.**
  The agent runtime's VM lifecycle/watchdog maps (`boot_watchdog`,
  `lifecycle_locks`, `serial_heal_reboots`, `vms_root`) previously unwrapped a
  poisoned `std` mutex and panicked, taking down unrelated VM operations after
  any thread panicked while holding one. They now log/recover the inner guard;
  the mirrored filesystem/VM state is revalidated before use, so the worst case
  is a stale entry the next observation corrects.
- **Migration reaper resume claims are single-winner and fail closed on
  heartbeat loss.** The pending→resuming claim is a strict compare-and-swap
  (one reaper pass wins; the stranded-`resuming` reclaim is a separate guarded
  transition) and source-VM resume still requires a fresh source-node
  heartbeat, leaving the VM paused for an operator if it is missing. A release
  write that updates 0 rows (lost race) now warns instead of assuming it
  landed. Known limitation, documented: the claim is not a cross-process
  lease, so the supported topology remains a single active control plane.

## [0.4.0-rc.8] - 2026-11-06

> **SUPERSEDED as the stable base (2026-11-29):** `main` advanced past the
> rc.8 cut with product changes no rc lane exercised, so `v0.4.0-rc.9` must be
> cut and qualified before a stable tag. See the Unreleased section above and
> the 2026-11-29 amendment in
> `docs/plans/2026-11-05-v0.4.0-field-qualification.md`. The rc.8 tag and
> assets are not rewritten. The "final release candidate" statement below
> describes the historical rc.8 cut; rc.9 supersedes it as the stable base.

> **Final release candidate for `v0.4.0` and the base for the stable tag.**
> Supersedes `v0.4.0-rc.7`, which is **disqualified**: the rc.7 pre-window
> upgrade drill on `field-host-1` reproduced two blocker-class defects.
> dnsmasq could not bind the DHCP server port because the non-root nwd unit
> lacked `CAP_NET_BIND_SERVICE` (B8), and an nwd restart discarded the
> in-memory topology table so the next policy update failed
> `not found: topology <id>` (B9, a failed documented recovery under plan
> §6.4/§6.9). rc.7 remains published and is not rewritten. Details and
> evidence are in
> [`01-rc6-blockers.md`](docs/evidence/production-readiness/v0.4.0/field-qualification/01-rc6-blockers.md).
>
> **Upgrade order:** rc.7 → rc.8 requires `chv-nwd` to be restarted before
> (or with) `chv-agent`, so the agent's startup replay reaches rc.8 nwd and
> seeds the journal. `chv-agent.service` already orders after
> `chv-nwd.service`; a combined `systemctl restart chv-nwd chv-agent` is
> correct.

### Fixed
- **DHCP could not bind its server socket (blocker; B8).** `chv-nwd` runs as
  non-root `chv` with only `CAP_NET_ADMIN CAP_NET_RAW CAP_SYS_ADMIN`;
  `net.ipv4.ip_unprivileged_port_start` is 1024, so every dnsmasq spawn
  exited `failed to bind DHCP server socket: Permission denied`. The unit's
  ambient and bounding sets now include `CAP_NET_BIND_SERVICE`, which the
  dnsmasq child inherits and which grants nothing beyond binding privileged
  ports. dnsmasq start remains a hard failure in `ensure_topology`: a
  topology that reports success with no DHCP server is the silent-success
  class behind B4/B8.
- **An nwd restart lost every topology and broke policy updates (blocker;
  B9).** `TopologyTable` was in-memory only, so after any documented nwd
  restart the next `SetFirewallPolicy` failed
  `set_firewall_policy failed: not found: topology <id> (NOT_FOUND)` and the
  operation ended `DISPATCH_FAILED`. nwd now journals the exact bridge-only
  `TopologySpec` protobuf atomically under
  `/var/lib/chv/nwd/topologies/<network_id>.pb` after a successful apply,
  removes it on delete, and replays the journal before binding its socket.
  A corrupt or ambiguous entry fails startup loudly rather than serving a
  partial table. Fabric topologies are deliberately not journaled: the
  stretched-L2 fabric is design-only and its provider owns its durable
  surface. The unit creates the journal directory (`0700 chv:chv`).
- **A restart also forgot the firewall/NAT guard (B9 follow-up).** Recovering
  the topology alone does not satisfy plan §6.4 ("policy and bridge
  re-materialize"): nftables state survives a process restart but not a host
  reboot, and the in-memory policy record is what re-scopes the interface
  guard on a NIC attach. The last requested firewall/NAT policy and version
  are now journaled under `/var/lib/chv/nwd/policies/<network_id>.json`,
  restored and re-applied fail-closed before serving, and removed on
  topology delete. Without it, a restart followed by an attach could leave
  the new tap outside CHV default-deny (the base hooks are `policy accept`;
  only the guard dispatches guest traffic into the policy chains). An
  unapplicable payload (malformed JSON, bad action/protocol/CIDR) is now
  rejected at the RPC boundary before it is journaled: replay is fail-closed,
  so a poison entry would crash-loop the daemon. IPv6 rule CIDRs are rejected
  too (the engine renders `ip saddr`/`ip daddr` only). A persisted entry that
  still cannot be re-applied fails with an error naming the exact journal
  file.
- **Firewall-rule validation now matches what the renderer can produce.**
  The BFF save gate requires canonical IPv4 CIDRs and decimal ports/ranges
  (it rejects IPv6, leading-zero forms nft may read as octal, `+` prefixes,
  reversed ranges, and a `dest_port` on a protocol without ports). nwd
  rejects the forms nft can never apply before journaling, and canonicalizes
  the rc.7-storable numeric forms (leading-zero or `+`-prefixed ports,
  mixed-radix ranges nft accepted under its octal reading, non-canonical CIDR
  prefixes) before rendering, so a stored rc.7 ruleset still renders instead
  of failing dispatch at the attach seam. Where rc.7 accepted a non-canonical
  form, rc.8 enforces the decimal value the operator wrote (`0443` → 443,
  `0100-0200` → 100-200); a decimal-reversed mixed-radix range keeps nft's
  values (`0100-99` → `64-99`) because rc.7 applied exactly that range, and a
  form rc.7 could not apply (`+443`, `600-0777`) is now applied at its decimal
  meaning. A payload that still cannot render leaves a rejection marker in
  memory (never in the journal, and the last valid journaled policy survives)
  so the attach is refused rather than left unguarded. `sctp` destination
  ports render when canonical (rc.7 ignored them); a legacy `dest_port` on
  `icmp`/`all`/unrenderable `sctp` is still applied with the port ignored and
  a warning, preserving rc.7 behavior.
- **Fabric overlay changes cannot add an unguarded interface.** A fabric
  apply grafts a consumer veth into the tenant bridge, and the guard set is
  what dispatches guest traffic into the policy chains (the base hooks are
  `policy accept`). If the network's last firewall/NAT save was rejected, both
  the overlay update and a fabric-carrying ensure now refuse before touching
  the datapath. If a rejection races a post-graft guard refresh, the handler
  removes the overlay, resets the bridge MTU, clears the persisted fabric
  generation, and reports that the overlay was rolled back; retry with the
  latest plan. If the removal itself fails, the error says the veth may
  remain grafted and unguarded. If the removal succeeds but the bridge-MTU
  reset fails, the error says the overlay was rolled back while the MTU may
  remain at the fabric value. The rollback is operator-visible: it tears down
  the network's fabric overlay rather than leaving a new veth outside the
  guard set.
- **The rc.7 → rc.8 upgrade started with an empty journal.** The agent now
  asks nwd which topologies it already owns and replays only the distinct
  bridge-only networks referenced by a live Core VM that nwd does **not**
  own, with bounded retries, before serving. Skipping an already-owned
  network matters: nwd recovers its journal before serving, and a VM
  definition is a create-time snapshot, so replaying it could roll a later
  CIDR/gateway change back. This seeds the journal for later nwd-only
  restarts, so the first policy update after the upgrade no longer fails
  `NOT_FOUND`. A failed ownership query falls back to replaying every
  network; the replay is best-effort and cannot block agent startup.
- **DHCP MAC→IP reservations died on nwd restart (B9 follow-up).** The
  `dhcp-hostsfile` lived under `/run/chv/nwd`, which systemd's
  `RuntimeDirectory=` wipes on every stop/restart; the restarted dnsmasq
  then no longer reserved the Core-assigned address. Reservations now live
  under `/var/lib/chv/nwd/dhcp/`, are created only when absent, and are
  removed only by topology teardown. A failed reservation unlink fails the
  delete closed (the idempotent retry clears it) rather than leaving a
  MAC→IP map a re-created network would inherit. Lease files stay under
  `/run` by design (B4).
- **Durable nwd state survived `--wipe` and package removal (B9
  follow-up).** A journal or reservation set from a deleted deployment would
  resurrect its bridges on a clean install. `install.sh --wipe`/re-run
  cleanup, the packaged `preremove.sh` (remove/purge only, never upgrade),
  and `dev-install.sh` now remove `${CHV_DATA_DIR:-/var/lib/chv}/nwd`.
  `scripts/integration/qual/m4.4-network.sh` asserts the persistent hosts
  path.

### Qualification
- Targeted Rust tests (`chv-nwd-core` 115 lib + 16 daemon + 24 fabric,
  `chv-agent-core` startup replay 9), packaging/architecture contract tests
  79/79, `cargo fmt`, clippy `-D warnings`, and shell syntax checks are green
  in the rc.8 candidate tree. **No rc.8 real-KVM lane, post-publication
  lane, or field day has run at tag time; none is claimed.** The rc.7 →
  rc.8 upgrade (nwd then agent), clean install, documented start with a
  guest DHCP lease and `login:` console, a policy change plus nwd restart
  with the reservation surviving, and two consecutive `--wipe` installs are
  required post-publication drills.
- One-time gap: reservations written by rc.7 under `/run/chv/nwd` are not
  migrated. The upgrade restart re-creates the topology but not the
  per-NIC reservations; a DHCP guest keeps its current lease until renewal,
  and a VM re-create (or a clean rc.8 install) repopulates the persistent
  file. The field drill uses cloud-init static addressing for the upgrade
  leg and exercises the reservation contract on the clean install.
- One-time gap: the rc.7 → rc.8 upgrade starts with an empty policy journal.
  The rc.7 nft guard persists in the kernel, so running guests stay filtered;
  the journal is seeded by the first attach-time policy application (the core
  runtime applies the NIC snapshot or the DP4 baseline before attach) or the
  operator's first policy update. The upgrade drill performs that update
  immediately and verifies the guard re-scopes. A clean rc.8 install has no
  such gap.

## [0.4.0-rc.7] - 2026-11-06

> **Disqualified and superseded by `v0.4.0-rc.8`; do not use it as the field
> or stable base.** Its pre-window upgrade drill reproduced B8 (dnsmasq
> cannot bind UDP/67 without `CAP_NET_BIND_SERVICE`) and B9 (an nwd restart
> loses the topology table, so the next policy update fails `NOT_FOUND`).
> The entry below is the historical rc.7 record; its tag and assets are not
> rewritten.

> **Final release candidate for `v0.4.0` and the base for the stable tag.**
> Supersedes `v0.4.0-rc.6`, which is **disqualified**: a clean install from
> the published rc.6 tarball reproduced four blocker-class defects and one
> operational install defect (B1–B5; B6 is the visible consequence of
> B1/B2). That same evidence exposed a second operational truth defect, B7.
> rc.7 changes the packaged agent unit, the agent boot verdict, every nwd
> dnsmasq spawn path, and three installer paths, plus the version string that
> local release-directory mode prints. rc.6 remains published and is not
> rewritten. Evidence:
> [`01-rc6-blockers.md`](docs/evidence/production-readiness/v0.4.0/field-qualification/01-rc6-blockers.md).

### Fixed
- **A VM could not boot with a NIC (blocker; B1).** `DeviceAllow=/dev/kvm rw`
  switches the agent to a closed device cgroup; `/dev/net/tun` was not
  allow-listed, so cloud-hypervisor failed
  `Couldn't open /dev/net/tun: Operation not permitted`, `vm.boot` returned
  500, and the VM stayed `Created` with no NIC. The packaged agent unit and
  its `docs/examples` copy now list `DeviceAllow=/dev/net/tun rw`. Tap
  ownership was not the cause: CH runs as `chv` with `CapEff=0` and attaches
  an ownerless nwd tap; no `CAP_NET_ADMIN` is required.
- **`start_vm` reported success on a failed boot (blocker; B2).** A non-2xx
  `vm.boot` was swallowed and the operation recorded `succeeded` while the
  VMM stayed `Created`; the BFF displayed the desired state. A boot failure
  is now a hard error unless a follow-up `vm.info` reports `Running` or
  `Paused`. The error carries the VMM body and observed state, and the same
  verdict applies on the re-spawn path.
- **A retried start could report `Running` with no NIC and a dead console
  (blocker; B6).** After a failed first boot, cloud-hypervisor could answer
  `204` with an empty `config.net`; stop/start never healed it. The start
  contract now compares `vm.info`'s `config.net` count with the `net` array
  persisted in `vm-config.json` and fails with
  `Delete and recreate the VM to recover.` No assertion is imposed on a VM
  created without NICs or on legacy state with no readable payload.
- **The default install had two owners of `10.200.0.1/24` (operational
  defect, plan §6.2; B3).** The installer created the legacy `chvbr0` with
  the gateway and the seeded default network was materialized by chv-nwd on
  `br-<id>` with the same address; the kernel routed guest traffic to the
  dead `chvbr0` and guest ARP failed. When seeding is enabled,
  `setup_network` now keeps IPv4 forwarding and the NAT rule but removes any
  legacy `chvbr0` bridge, its persisted networkd/ifupdown config, and its NAT
  rules, then does not create it; `assert_single_gateway_owner` fails the
  install unless exactly one interface owns the gateway.
  `INSTALL_CHV_NO_SEED=1` retains the legacy bridge path. A package-only
  upgrade does not edit host network configuration, so an rc.6 host needs the
  one-time removal documented in the rc.7 release notes.
- **DHCP could never serve a lease (blocker for the documented network
  profile; B4).** dnsmasq had no writable lease file and its compiled
  default (`/var/lib/misc/dnsmasq.leases`) is outside nwd's
  `ProtectSystem=strict` writable roots, so it exited `Permission denied`.
  `executor.rs`, `dhcp.rs`, and `dns.rs` now pass
  `--dhcp-leasefile=/run/chv/nwd/dnsmasq-<network_id>.leases`; stop and
  cleanup remove it with the other dnsmasq runtime files.
- **`install.sh --wipe` could not install twice (blocker; B5).** `--wipe`
  removed `/etc/chv` and regenerated the node identity while retaining
  `core.db`, the runtime-authority lease, and the node-cache archive. The
  new agent crash-looped on `Identity(Conflict)`. After every Core writer is
  stopped and before the identity is regenerated, `--wipe` now removes
  `core.db` plus its WAL/SHM/journal, the
  `.core.db.cellhv-runtime-authority.lease`, the `node-cache-v1.archive`,
  and its authority lock. `--wipe` is otherwise a full teardown: it also
  removes `/etc/chv` (including its certificates) and the legacy agent
  certificate copies. The authority-state step is scoped to those seven
  paths, and normal stop/restart never removes them.
- **The install record named the wrong version (operational truth defect;
  B7).** In local release-directory/tarball mode the installer printed
  `Version: 0.3.0` and wrote that line into the rc.6 install transcript while
  installing `0.4.0-rc.6`: `resolve_version` reported the offline fallback pin
  instead of the `chv-<version>-linux-amd64` artifact it was reading.
  `version_from_release_dir()` now derives the artifact version from that
  name; an explicit `INSTALL_CHV_VERSION` still wins, and `fallback_version`
  remains `0.3.0` for the genuine offline/air-gapped path. The rc.6 line is
  preserved as evidence and annotated in the blocker report.

### Qualification
- **Pre-window clean-install drill (rc.6, published artifact).** Run 3 on
  `field-host-1` reached `rc=0`; the default start then produced
  `boot_http=500`, `state_after=Created`, and a 0-byte console. A runtime
  device-cgroup allowance for `/dev/net/tun` on the unchanged nwd tap proved
  the full path (`start_http=200`, `carrier=1`, five tun fds, a
  75,616-byte console, cloud-init `finished`). Duplicate-gateway, dnsmasq
  lease, and `--wipe` identity evidence is in the blocker report. This is a
  pre-window mechanism probe, **not** a field day.
- Targeted Rust tests (`chv-agent-runtime-ch` 138, `chv-nwd-core` suites),
  packaging contract tests 18/18, clippy `-D warnings`, and shell syntax
  checks are green at the rc.7 commit. **No rc.7 real-KVM lane,
  post-publication lane, or field day has run at tag time; none is
  claimed.** The clean install, upgrade, DHCP lease, policy change, nwd
  restart, and two consecutive `--wipe` installs are required
  post-publication drills.

## [0.4.0-rc.6] - 2026-11-06

> **Disqualified and superseded by `v0.4.0-rc.7`; do not use it as the field
> or stable base.** A clean install from the published rc.6 tarball
> reproduced four blocker-class defects and one operational install defect
> (B1–B5): no `/dev/net/tun` device allowance, a swallowed `vm.boot`
> failure, a duplicate default gateway, an unwritable dnsmasq lease file,
> and a `--wipe` identity conflict. The entry below is the historical rc.6
> record; its tag and assets are not rewritten.

> **Final release candidate for `v0.4.0` and the base for the stable tag.**
> Supersedes `v0.4.0-rc.5`, which failed the field plan's §6.4 "agent restart
> with running VMs" drill blocker-class (#732). rc.6 changes the agent
> runtime, the packaged agent unit, and the final removal paths; the rc.2
> real-KVM lane does not cover them. rc.5 remains published and is not
> rewritten.

### Fixed
- **Agent restart killed every running VM and wedged the node (blocker;
  #732).** On the rc.5 unit, `systemctl restart chv-agent` with a running VM
  took 76 s, hit `TimeoutStopSec=75`, and systemd SIGKILLed the cgroup —
  killing cloud-hypervisor. Three independent causes: (a) `KillMode=mixed`
  SIGKILLs the rest of the cgroup when the main process exits; (b) the
  graceful shutdown drain half-closed the serial socket (`SHUT_WR`) but
  never unblocked the dedicated `spawn_blocking` reader, so Tokio's runtime
  drop waited forever; (c) `RuntimeDirectory=chv` made systemd remove
  `/run/chv` recursively, unlinking the separately-managed
  `chv-stord`/`chv-nwd` sockets — the supervisor then double-spawned
  duplicates that died on the already-bound metrics ports, leaving the node
  `Failed` and `CreateVm` refused. A plain stop/start reproduced (c) without
  any crash. The unit now uses `KillMode=process` (VMs outlive the agent and
  are adopted on restart) and `RuntimeDirectory=chv/agent`. The shutdown
  drain now waits for a bounded settle — a 200 ms floor, consecutive empty
  receive-queue probes on the fast path, and a shared 1 s deadline — before
  issuing `shutdown(SHUT_RD)`, so the blocking readers see EOF instead of
  holding the process until `TimeoutStopSec`. The empty-probe streak is a
  signal, not proof the peer stopped writing (the concurrent reader shares
  the queue, and the deadline can fire right after a data-returning probe);
  a write-after-shut window remains and degrades to the pre-fix,
  `vm.reboot`-recoverable behavior.
  Pty-transport consoles (no `shutdown(2)`) now poll the draining latch
  instead of staying parked. Regression tests cover the late-write window,
  the live-reader unblock, the Pty reader, and the unit contract.
- **Removal left running VMs and host network state behind (blocker).**
  `KillMode=process` deliberately lets VMMs outlive `chv-agent`, but the
  removal paths did not stop them: package remove/purge, `install.sh --wipe`
  and re-run cleanup, and `quick-install.sh --uninstall` now terminate
  CHV-owned cloud-hypervisor processes before the binaries and data go away.
  Those paths — and `preremove.sh` on remove/purge, never on upgrade — also
  tear down the host state nwd materializes outside `/var/lib/chv`:
  per-network bridges, namespaces, CHV tap slaves, and `inet chv-*` nftables
  tables for both hex and operator-chosen ids (including the literal
  `default` network: `ns-default`, `chv-default`, `chvbr0`), derived from
  the control-plane database plus the CHV-owned object names. They also
  remove the live and persisted `MASQUERADE` rules, the CHV sysctl file,
  and the networkd/ifupdown drop-ins, and every final path clears stale
  failed unit state. `install.sh --wipe` and
  `quick-install.sh --uninstall` additionally remove the `install.sh` UI
  tree, migrations, and nginx site; package removal and an `install.sh`
  re-run do not own those paths. A sandboxed test runs all three shipped copies
  (including `preremove.sh` under dash) against fake host tools and proves
  non-CHV objects survive. This closes the field-plan §6.9 "network residue
  that survives documented cleanup" blocker identified while qualifying the
  rc.6 restart fix; the pre-window removal drill re-verifies the teardown
  once rc.6 is published.

### Qualification
- **Blocker reproduction (published rc.5, field host).** Three runs:
  `systemctl restart chv-agent` with one running VM took 76 s, expired
  `TimeoutStopSec=75`, and systemd SIGKILLed the cgroup, killing
  cloud-hypervisor; a direct `SIGTERM` blocked in the serial-console read; a
  plain stop/start removed `/run/chv/{stord,nwd}` and left the node
  `Failed`/`Degraded` with duplicate-spawn `Address already in use` errors.
  Recorded in #732.
- **Unit-half drill (pre-publication, not field evidence).** The rc.6 unit
  on the published rc.5 binary: restart `rc=0` in 76 s (the old drain still
  reached the timeout), VMM alive with the identical start time, stord/nwd
  PIDs and socket inodes unchanged, adoption succeeded, zero duplicate
  spawns, node `TenantReady`/`Healthy` at +1 s. This isolates the
  `KillMode`/`RuntimeDirectory` change.
- **Removal drill (fix branch).** `scripts/quick-install.sh --uninstall
  --purge` terminated the live VMM and left no CHV bridge, tap, netns,
  `inet chv-*` table, live or persisted NAT rule, sysctl/networkd config,
  `/etc/chv`, `/var/lib/chv`, `/var/log/chv`, `/run/chv`, `/opt/chv`,
  migrations, or nginx site. Stale failed-unit state is cleared by the final
  paths; the pre-window drill re-runs this end to end once rc.6 is published.
- Packaging tests 14/14 (all three shipped removal copies under dash and bash
  `pipefail`), Rust agent 133/133, drain 8/8, invariants 174 ok / 0 fail;
  each new regression test was mutation-verified against its fix. Required CI
  was green on #733. **No real-KVM lane or post-publication lane has run on
  the rc.6 runtime at tag time; none is claimed.**

## [0.4.0-rc.5] - 2026-11-06

> **Final release candidate for `v0.4.0`.** The rc.5 runtime is unchanged
> from rc.2/rc.3/rc.4. The delta is the repo-only quick installer (#727), the
> qualification invariants, and documentation.

### Fixed
- **Quick install could complete with no enrolled node (blocker; #727).**
  `scripts/quick-install.sh` started `chv-agent` in `start_services`, before
  `seed_admin_user` performed its offline (`chv_sqlite_offline`, #722)
  direct SQLite writes. The control-plane stop landed inside the agent's
  single, non-retrying enrollment attempt. Enrollment failed with a
  transport error; the agent kept its pre-enrollment certificate
  (`CN=chv-agent`) and the configured UUID `node_id`, so every later
  publish was rejected as an impersonation attempt
  (`peer node_id mismatch`). The installer returned `rc=0` and the WebUI
  worked, but `nodes` stayed empty. This is the defect the rc.4
  post-publication lane caught as `FAIL node enrolled and visible
  (timeout)` (run
  [42148690329](https://github.com/o3kio/chv/actions/runs/42148690329)).
  `start_services` now starts only stord/nwd; a new `start_agent` runs
  after `seed_admin_user` on a fresh install (or immediately on a re-run).
- **A documented re-run destroyed the enrolled agent identity (blocker;
  #727).** Re-running the quick installer (the advertised upgrade path)
  deleted `agent-cache.json`, re-staged the pre-enrollment certificate, and
  left the already-consumed one-time bootstrap token in place. The agent
  could not re-enroll, kept `CN=chv-agent` plus the configured `node_id`,
  and was rejected as an impersonator; the old node row's `enrolled_at`
  made the installer print `Local agent enrolled` anyway. The agent unit's
  `RuntimeDirectory=chv` also removes `/run/chv` on stop, deleting the
  stord/nwd sockets and any certs staged before the restart. A re-run now
  preserves a usable enrolled identity (cache `enrollment_complete=true`
  plus its durable cert/key/CA present); only a missing or incomplete
  identity clears the cache, mints a fresh token, and seeds it. On a
  re-run, `start_agent` stops the agent, restarts stord/nwd afterwards,
  waits for both sockets, stages the certs, and starts the agent.

### Qualification
- Invariants pin the fresh-install ordering, re-run identity preservation,
  cert staging after the agent stop, the stord/nwd socket wait, and
  stop-before-restart ordering. Each pin fails when its regression is
  reintroduced. `tests/scripts/qual-harness-invariants.sh` is 174 ok /
  0 fail.

> **`v0.4.0-rc.4`'s quick installer has both defects.** Its tarball,
> package, and upgrade path is unaffected and passed its post-publication
> lane, but the quick installer can complete with no enrolled node and a
> re-run destroys the enrolled identity. Do not use the rc.4 quick
> installer for a new install or an upgrade. rc.4 remains published and is
> not rewritten.

## [0.4.0-rc.4] - 2026-11-06

### Fixed
- **Quick-install data loss (blocker; #725).** `scripts/quick-install.sh`
  seeded the bootstrap admin (the idempotency `SELECT` and the `INSERT`) with
  the `sqlite3` CLI after `start_services`, while `chv-controlplane` was
  running. As in the #722 install defect, the CLI checkpointed and unlinked
  `controlplane.db-wal`/`-shm` when it closed, while the live service kept
  those inodes open. Every API write acknowledged afterwards — the documented
  first-login password rotation, created users, configuration and audit
  writes — went into the unlinked WAL and was lost on the next restart or
  upgrade. Reproduced on the published `v0.4.0-rc.3` quick installer: four
  `controlplane.db-wal (deleted)` and one `controlplane.db-shm (deleted)`
  handles, `POST /v1/auth/change-password` returned 200 and the new password
  logged in, then 401 after `systemctl restart chv-controlplane`; a created
  user was gone.
  The quick installer now uses `chv_sqlite_offline` (stop → write as `chv` →
  start → wait for `/health`) for the admin check and insert, matching
  `scripts/install.sh`, and reads enrollment from a snapshot copy of the
  database instead of opening the live WAL. A failed read or restart is now
  fatal, instead of a silent success with the control plane down. No schema,
  migration, or runtime-binary change.
> **`v0.4.0-rc.3`'s quick installer has this defect.** The rc.3 tarball and
> package install path (`scripts/install.sh`) is fixed (#722), but the
> quick-install script at the rc.3 tag is not. Do not use the rc.3 quick
> installer for a new install; rc.3 remains published and is not rewritten.

### Qualification
- **Candidate-mode quick leg (#725).** `fresh-host.sh` gained
  `--quick-install-candidate`; the workflow sets it when the dispatched tag
  equals the quick-install version. A post-publication run that installs
  `0.4.0-rc.4` (the binaries report the base `0.4.0`) now runs
  `check_bringup` **and** `check_credential_persistence` instead of the
  weaker previous-release assertions. The rc.3 quick leg did not run the
  persistence gate, which is how the defect escaped that lane.
- Offline invariants pin the quick installer's admin check, admin seed, and
  enrollment snapshot to the offline/snapshot helpers; reverting only the
  idempotency read now fails the suite.

## [0.4.0-rc.3] - 2026-11-06

### Fixed
- **Clean-install data loss (blocker; #722).** The installer wrote the
  bootstrap admin row and the temporary `must_change_password` flag with the
  `sqlite3` CLI while `chv-controlplane` was already running. When the CLI was
  the last connection to close, it checkpointed and unlinked
  `controlplane.db-wal`/`-shm`, while the running control plane kept those
  inodes open. Every API write acknowledged afterwards — the documented
  first-login password rotation, user creation, configuration and audit
  writes — went into the unlinked WAL and was lost on the next restart or
  upgrade. Reproduced on published `v0.3.0` and `v0.4.0-rc.2` clean installs:
  the rotated password returned 200, then 401 after
  `systemctl restart chv-controlplane`, and a created user was gone.
  The installer now runs direct SQLite writes with the control plane stopped
  (`chv_sqlite_offline`: stop → write as `chv` → restart → wait for
  `/health`), so the service reopens the current database path. This applies
  to the admin seed, the install-time flag clear, and the cleanup restore.
  No schema, migration, or database-format change.
- **A refused re-run no longer mutates the live deployment (#722).** The
  `EXIT` trap always restored `must_change_password=1`, even when a re-run
  correctly refused at the persistent-data guard. That revoked the operator's
  current session (`403 PASSWORD_CHANGE_REQUIRED`). The installer now tracks
  whether this run actually cleared the flag (`ADMIN_FLAG_MANAGED`) and only
  restores it in that case.

> **`v0.4.0-rc.2` has this clean-install data-loss defect and must not be
> used for new installs.** It remains published and is not rewritten. Do not
> promote it to stable. Any data written through the API during a process
> lifetime of an rc.2 (or rc.1/v0.3.0) clean install may already have been
> lost on a restart; verify operator accounts and configuration after
> upgrading.

### Qualification
- **API-only fresh-host lane (#723).** The upgrade leg drives the product only
  through its own API (`POST /v1/auth/change-password`,
  `POST /v1/users/create`, `POST /v1/users`); the previous live-database
  `sqlite3` fixture caused `database disk image is malformed` and could not
  convict the product. The leg also restarts the previous release once before
  its pre-upgrade writes, because `v0.3.0`/`rc.1`/`rc.2` installers have the
  defect; the clean-install leg asserts the candidate itself does not need
  that repair.
- **Credential persistence gate (#723).** The clean-install and candidate
  quick-install legs restart the control plane, re-authenticate with the
  rotated password, and fail if any pooled connection still holds a
  `controlplane.db-wal (deleted)` inode.
- Offline harness invariants updated to guard the API rotation and
  persistence checks and to reject a live-database `sqlite3` writer.

## [0.4.0-rc.2] - 2026-11-05

### Fixed
- **Node version truth after an in-place upgrade (#720)**: the node API and
  cluster summary now report the agent version carried by the agent's
  periodic `ReportServiceVersions` report. Only enrollment used to write
  `nodes.agent_version`, so a package upgrade could leave the node row
  showing the previous release while the running binaries reported the new
  one (observed on the `v0.4.0-rc.1` fresh-host run). The refresh is a no-op
  when the reported version is unchanged, and a regression test covers
  `rc.1` → `rc.2` through `POST /v1/nodes`. The `node_inventory.chv_*_version`
  columns remain enrollment-time values and have no readers; the code records
  that boundary.

### Qualification
- **Harness-only corrections (no product behavior).** The qualification
  deploy leg now asserts the first-enrollment `node_bootstrap_results` row
  (`success = 1` on the issued identity, #709), and the m4.8
  metric-cardinality verdict compares the post-first-lifecycle warm sample
  to the at-rest sample. The #702 registry families are fixed-label and
  materialize on first use, so the old pre-work baseline counted that
  one-time jump as unbounded growth. The absolute cap (≤ 200 series) is
  retained.
- The full real-KVM lane (m4.3–m4.8) is green on the rc.2 product+harness
  tree in run
  [42067288852](https://github.com/o3kio/chv/actions/runs/42067288852);
  the deploy leg recorded the #709 bootstrap result row and the m4.7 F7
  sweep recorded zero live stord sessions (#711). The tag adds
  documentation only on top of the run tree.

## [0.4.0-rc.1] - 2026-11-05

### Fixed
- **Installer (quick-install runtime contract + minimum supported
  release — #556 qualification)**: the one-line installer now starts a
  working `chv-stord`/`chv-nwd` on the `.deb`/`.rpm` leg without waiting
  for a reboot. Two package-install gaps surfaced during qualification:
  (1) `chv-stord.service` runs as `chv` and reads `/etc/chv/stord.toml`
  (`root:chv-stord 0640`); a release whose postinst predates the #507
  grant (v0.3.0 did) leaves that file unreadable, so the installer now
  enforces the group membership itself rather than trusting the installed
  release's postinst; (2) `/run/netns` — in `chv-nwd`'s
  `ReadWritePaths` — is created by the package's tmpfiles entry at boot,
  but the quick path starts units immediately after install, so nwd could
  not start until a reboot. Both are now applied by a shared
  `ensure_runtime_contract` step for every artifact leg (idempotent group
  grant + `systemd-tmpfiles --create`), and the package postinst applies
  the same tmpfiles entry on a live host. The installer also refuses
  releases older than **v0.4.0**: the quick path configures the #447 D3
  serving shape (control plane serves the static WebUI and its own
  metrics listener), which v0.3.0 predates, so installing v0.3.0 left a
  404 UI. During the v0.4.0-rc.N window `latest stable` is still v0.3.0;
  the documented pin is `--version 0.4.0-rc.1`. `docs/DEPLOYMENT.md`
  records the boundary.
- **Packaging (`.deb`/`.rpm` upgrade over an `install.sh` deployment —
  #666 fresh-host qualification)**: the package postinst now synchronizes
  its schema migrations into the migrations directory a preserved
  `scripts/install.sh` deployment points at (`/usr/local/share/chv/
  migrations`), and applies the shipped `/run/netns` tmpfiles entry on a
  live host. `install.sh` keeps its migrations under `/usr/local/share/chv`
  while packages install `/usr/share/chv/migrations`; upgrading the
  packages in place left the preserved `controlplane.toml` pointing at the
  previous release's migration set, so the upgraded binary started against
  a pre-upgrade schema and crash-looped. The postinst copies only absent
  (immutable) migration files into the configured directory — it never
  rewrites the preserved config — so the forward-only migration applies and
  the upgraded deployment comes up.
- **Release workflow (optional guest monitor-agent package)**: the Build
  job uploaded five binaries, but `packaging/nfpm/chv-monitor-agent.yaml`
  packages a sixth (`chv-monitor-agent`, ADR-026/#602), so the Package job
  died at `build-packages.sh --skip-build` with
  `matching "./target/release/chv-monitor-agent": file does not exist` and
  no `v0.4.0-rc.1` assets were published. The `release-binaries` artifact
  and the executable-bit restore now include the monitor agent, the
  package-file check requires its `.deb`/`.rpm`, and an offline invariant
  asserts every `target/release/*` binary named by `packaging/nfpm/*.yaml`
  is both uploaded and chmodded by the release workflow.
- **Release assets (RC package filenames — GitHub sanitization)**: GitHub
  replaces characters outside `[A-Za-z0-9._-]` in release-asset names with
  `.`, so the published RC packages were named
  `chv-controlplane_0.4.0.rc.1_amd64.deb` while the published `SHA256SUMS`
  and the quick installer still referenced
  `chv-controlplane_0.4.0~rc.1_amd64.deb`; a pinned quick-install could not
  find an asset and checksum verification of downloaded files failed.
  `build-packages.sh` now emits the GitHub-safe filename before checksums
  are generated, `check-package-files.sh` validates that name, and the
  quick installer resolves the published asset version separately from the
  package's internal `Version` (which keeps `~` so `0.4.0~rc.1` still sorts
  below `0.4.0`). Nightly assets get the same consistency fix.
- **migration (detached agent-task cancellation across restarts — #656)**:
  `MigrateVm` is fire-and-forget, so the source *and* destination agents keep
  detached tasks after the control plane restarts, the reaper force-fails a
  stale row, the state machine rolls back, or an operator cancels an
  already-terminal row. Nothing could abort those orphans. The wire now has
  `MigrationControlService.CancelMigration` (agent-served; rejects a request
  naming another node and refuses core-managed mode), which flips the task's
  cancellation token so it can resume a paused source VM, then force-aborts it
  after a bounded grace if it has not exited. A task inside a Cloud Hypervisor
  send/receive transfer is not force-dropped (that would not stop the VMM
  transfer) and the RPC reports `Unavailable` so the control plane retries
  instead of confirming; the agent's own migration-call bound is now two hours
  (was ten minutes, which could cut a legitimate large-VM transfer); if that
  bound expires, or the VMM reply is lost after the request was delivered,
  while Cloud Hypervisor may still be transferring, the task is sealed as
  "outcome unknown" and stays tracked so that agent process can never falsely
  confirm a cancellation, and the source VM stays paused. A restart is the only
  mechanical clear; the next drain then reports `not_tracked`, which re-enables
  the ordinary resume gate only for a row already in `pending`/`resuming`
  without an ambiguous interrupted phase. Verify the VM and set
  `reaper_resume_state = 'blocked'` before restarting the agent if the row is
  queued for resume and the destination may own it. The reply confirms the task actually stopped
  (`Unavailable` keeps the row pending otherwise). A bounded
  registry tombstone signals a delayed `MigrateVm` that registers after a
  `not_tracked` reply, and force-aborts it unless it has already entered a
  non-cancellable VMM transfer window. The control plane queues cancellation durably in
  `migrations.agent_cancel_pending` (migration `0070`; plus
  `agent_cancel_confirmed_at`, `agent_cancel_attempts`,
  `agent_cancel_last_attempt_at`, `agent_cancel_last_error`) on every terminal
  `Failed`/`RolledBack` transition (including agent-reported progress and
  operator cancels of already-terminal rows), on restart reconciliation, and
  on the reaper's force-fail; `Completed` is never queued and clears any stale
  marker. Migration `0070` also backfills recent pre-upgrade terminal orphans.
  The reaper drains up to 8 rows per tick, signalling both endpoints with a 5 s
  per-call bound (the connect handshake is bounded too), before the
  source-resume pass. `cancelled=false`/`not_tracked` is success (the agent
  restarted and the task is gone), while transport failures leave the row
  queued and rotate it behind untouched rows via the attempt timestamp. A
  permanent refusal (`Unimplemented` on a core-managed/pre-#656 agent,
  `InvalidArgument` for a misroute) is parked in `agent_cancel_last_error`
  once no endpoint remains retryable, instead of retrying forever, and the
  source VM is not auto-resumed until the cancel is confirmed (a parked
  refusal keeps it paused for operator review). A `Completed` report that
  arrives after the row was terminalized `Failed`/`RolledBack` also blocks
  auto-resume: the detached agent may have finished the transfer, so the
  destination could own the VM. Even a confirmed cancel must settle for 30 s
  (the agent's report interval) before the source is auto-resumed, so a queued
  terminal report cannot race the resume. An agent-reported `Completed`
  migration is finalized by resuming the destination VM first (pause-first
  mode leaves it paused), recording any resume failure in `error_message` and
  `chv_migration_destination_resume_failures_total` while still moving
  placement; a failed resume is operator-visible instead of silently losing
  the VM. The resume paths also read `desired_generation` (the actual column)
  instead of a non-existent `generation`, which had made both the source and
  destination resume lookups fail.
  Tests: agent UDS cancel service (tracked task aborted, cooperative
  cleanup before hard abort, stop-confirmation timeout, `not_tracked` retry,
  misrouted/empty-op refusal, missing-token refusal, core-managed refusal,
  late-registration tombstone), store queue/confirm/attempt/batch/fairness
  semantics and parked-error reset, terminal-transition and terminal-race
  queueing, completion refusal for `Failed`/`RolledBack` and
  cancel-pending rows (an agent-reported `Completed` row completes
  idempotently and still moves placement),
  agent-reported terminal queueing, post-restart operator-cancel queueing,
  resume gating while a cancel is pending or permanently refused (and after a
  late agent-reported `Completed` on a terminal row), the 30 s settle window
  (including a real UDS resume after it and reclaim of a stranded `resuming`
  row), destination resume before placement with a recorded resume failure,
  the post-memory-migration decision, a sealed (outcome-unknown) transfer that
  can never confirm a cancel (including a lost VMM reply), an
  already-running resume treated as a no-op so a reclaimed `resuming` row
  converges, a paused source kept paused on an unknown send outcome, real
  `NodeClient` invalid-argument preservation, and reaper drains for both
  endpoints, `not_tracked`, partial/unreachable retry (including a permanent
  refusal alongside a retryable endpoint), token attachment, bad token,
  timeout, connect stall, and permanent refusal. Refs #656.
- **migration (direct-gRPC stop-the-world gate + dispatch config — #656)**:
  `LifecycleService::migrate_vm` is reachable directly, not only through the
  BFF/CLI, and previously accepted `pause_first=false` there. It now rejects
  absent/false `pause_first` with `InvalidArgument` before any operation,
  state write, or dispatch, mirroring the BFF. The same pre-journaling gate
  rejects a `node_id` that is not the source, a self-migration, a VM whose
  recorded placement is not the source node, and node references containing
  `:` (the correlation-id delimiter — a `:`-bearing id would otherwise be
  truncated into a different node pair at dispatch). **Dispatch metadata**:
  the migration discriminator (`source=…:dest=…[:pause_first=true]`) is now
  written in the operation INSERT itself, so the orchestrator always has the
  config it needs; the previous post-hoc UPDATE could leave a `Pending`
  operation with a NULL correlation id, a state neither the claim loop nor
  the reaper revisits. A caller-id replay is only re-accepted when it names
  the same operation type, VM, and configuration, and the existing operation
  is still `Pending`/`Accepted`; the re-accept is conditioned on that state so
  a concurrent claim cannot be resurrected. Tests: 10 migration-path rows (both
  gate variants with zero journaling, the positive correlation round-trip,
  placement/self-migration/delimiter/unplaced rejections, replay redirect
  refusal, terminal replay refusal, and foreign-operation refusal). Refs #656.
- **resource IDs (128-bit, #664)**: persistent resource and operation IDs are
  now 128-bit (32 lowercase hex characters via `chv_common::gen_resource_id()`)
  instead of 32-bit, and the eBPF `vm_key` / `struct rule_key.id` width was
  widened to match. Existing 8-character IDs remain valid; node certificate
  serials stay 8 characters because their format is externally pinned.
  Dnsmasq scopes and ingress-eBPF attachment now use the shared
  `bridge_name_for_network` derivation, so a 32-character network ID is
  truncated and hashed to the 15-character IFNAMSIZ limit instead of producing
  an invalid `br-<full-id>` interface name.
- **Wave 2 pre-production P0 close-out (ratified 2026-11-03)** — six lanes, each with tests or scripted evidence:
  - **control plane authz (#651)**: every node-scoped lifecycle RPC, the four reconcile `apply_*_desired_state` handlers, and `ReportMigrationProgress` now bind the wire `node_id` to the mTLS peer identity. `MigrationProgress` gained `node_id` (field 9) and every agent producer stamps its own id. A compromised cert for node A can no longer mutate node B. Four two-identity regression tests; the only exemptions are documented (`enroll_node`, and control-plane-internal non-agent dispatch paths).
  - **migration reaper (#652)**: reaps on **progress liveness** (`updated_at`) instead of `started_at`, so a multi-hour but reporting migration survives; the failure UPDATE is guarded against a racing progress report. Source-VM resume now requires a terminal row, `max(stall timeout, 90 s)` of silence, and a fresh source-node heartbeat — otherwise the VM stays paused for an operator. `CHV_MIGRATION_STALL_TIMEOUT_SECS` overrides the 7200 s default.
  - **single-instance guard (#653)**: `chv-controlplane` takes an exclusive non-blocking `flock` on `${runtime_dir}/controlplane.lock` before opening/migrating SQLite. Kernel-released on exit (no stale-lock recovery), file `0600`, symlink path rejected.
  - **installer (#646, #647, #667, #668, #669)**: GPG verification of the tarball checksum sidecar when a release key is configured; local-tarball sha256; arm64 fails closed before downloads; no `/tmp` image fallback plus a digest override; quick-install monitoring migrations/config; all SQLite writes run as the `chv` user with `-wal`/`-shm` ownership repair. Negative signature path is now a CI step.
  - **release/CI (#650, #648)**: `ci.yml` is reusable via `workflow_call`; release publication requires the same quality gate plus `cargo audit`/`cargo deny`; signing is isolated in a protected read-only job; `publish-repo` needs the full chain; Vitest runs in CI; cosign tarball signatures are uploaded/published alongside GPG.
  - **backup posture (#654, #655b)**: backup/restore is **hard-fenced** — every API route answers `501 NOT_IMPLEMENTED`, the WebUI navigation/actions are removed, the scheduler creates no new jobs, and tenant-data backup is documented as the operator's responsibility. Retention no longer deletes a DB row when remote artifact deletion fails (the row is kept and retried, with a failure metric), so artifacts cannot be silently orphaned.
  - **docs truth (#649)**: `PHASED_IMPLEMENTATION_PLAN.md` is marked historical and the deleted `UpgradeOrchestrator`/`SystemdNodeUpgrader` claims are corrected; `monitoring/README.md` no longer claims CI runs `promtool`; `docs/GAP_ANALYSIS.md` reflects ADR-029 as accepted-but-unimplemented; the migration reaper's no-progress semantics are corrected in the component spec and `OPERATIONS.md`.
- **installer (release tarball verification — #646, checksum leg)**: `scripts/install.sh` now downloads the published `chv-<version>-linux-amd64.tar.gz.sha256` sidecar and refuses to extract the tarball unless the digest matches; a missing or mismatched sidecar aborts before anything is installed. The nginx edge the installer writes now rejects `/internal/`, so the loopback-only `/internal/bootstrap-token` handler cannot be reached through the proxy. The firmware download-failure hint now includes the pinned digest check instead of suggesting an unverified download.
- **agent runtime (VM metrics were silently zero — #602, gate G1, the G0b-recorded production defect)**: `vm_counters` parsed a `/cpus/usage/cpu_seconds` + top-level `net`/`block` object schema that matches **neither** the qualified Cloud Hypervisor v53.0 pin nor v43.0 — the pinned `vm.counters` is a flat device-keyed map (`_disk0`, `_net1` → int64 counters; G0b fixture-verified, `docs/evidence/native-monitoring/g0b/`) — so every lookup missed and VM CPU, memory, disk and network metrics were zero end-to-end (the control plane's zero-guard then suppressed the `vm_metrics` inserts entirely). Disk/net now parse the flat map through the G0b-fixture-tested parser in the new `chv-monitoring-core` crate; a field whose sum is unavailable (a device missing it) flattens to `0` only for the legacy `VmStateReport` transport, documented on `VmCounters` (the v1 sample path carries quality markers instead). VM host CPU is measured on the **identity-fenced VMM process** (`/proc/<pid>/stat` utime+stime deltas, epoch-scoped to the process's start ticks — the pinned API exposes no CPU counter): the first interval and any epoch crossing (VMM restart, pid recycle) emit no rate rather than a fabricated spike or negative. `memory_bytes_used` is the host-accounted VMM-process `VmRSS` (explicitly not the guest working set); `memory_bytes_total` is filled from the VM spec (`VmRecord.memory_bytes`) at the state-report call site — configuration, not measurement. Real-host evidence on KVM with the digest-verified pin (env-gated test `g1_real_vmm_counters_measure_real_load`; CI skips without KVM): a booting 2-vCPU noble guest measures **155.4%** of one core through the real `/proc` deltas, disk counters 31,562,752 → 131,572,736 bytes, RSS 75 → 302 MB, and a VMM restart resets counters to the per-process base (31,562,752 — the exact G0b base) with no CPU rate across the epoch boundary. Also **fixed in the same gate**: `/metrics` host CPU came from a fresh `sysinfo::System` per scrape whose single refresh yields the **since-boot average** — a constant-ish number that is not the current load; it now comes from a process-global retained collector (two refreshes separated by sysinfo's minimum interval; first scrape reports 0 until the second, sub-interval scrapes retain the last valid reading; memory/disk semantics unchanged — `used = total − available` is exactly sysinfo's own `used_memory`). Gate G1 evidence: `docs/evidence/native-monitoring/g1/`. Refs #602.
- **tests (de-flaked deadline-sensitive and supervisor tests — #573)**: three full-suite-only flake classes, eight distinct fixes. (1) **`connected_probe_enforces_total_deadline_against_trickle_peer`** (chv-agent-runtime-ch): redesigned — the trickle peer now streams a header line that can never complete (`"HTTP/1.1 200 OK\r\n"` repeated contains no `\r\n\r\n`), so the probe's only timely exit is enforcing its total deadline. The wall-clock tightness assert (`elapsed < 250 ms`) that flaked under scheduler noise is replaced by a 5 s hang backstop; the discrimination itself is now load-insensitive and stronger: a missing or per-read-fresh deadline keeps the probe reading the endless trickle until the 256-byte response cap rejects the stream with a non-timeout error (~3.8 s at the trickle cadence), failing the error-kind assert — sabotage-verified (fresh per-read timeouts fail exactly that assert). Completing the load-insensitivity, the probe's reads (`read_chunk`) now retry on `EINTR` — at the deadline boundary a signal (e.g. `SIGCHLD` from a concurrent child exiting elsewhere in the process) interrupted the blocking read and surfaced as `Interrupted` instead of the timeout, failing the same assert (reproduced under full-suite load at ~10–17% of runs, pre-existing on main); each retry re-ratchets the read timeout to the remaining budget, so the retry cannot extend the total deadline. (2) **`broadcaster_recovers_the_full_backlog_from_ch_flush_sessions`** (chv-agent-runtime-ch): the two load-sensitive bounds are recalibrated — the full-backlog deadline 10 s → 30 s (~56× the ~0.54 s healthy signature for the 96 KiB backlog; the primary parked-reader discriminator — a parked reader needs ~350 re-trigger rounds ≈ ~35 s) and the flush-session break budget 16 → 240 (reader starvation under full-workspace parallelism produces ~one break per 100 ms re-trigger round; the worst observed starvation is ~16.5 s — 165 breaks, captured under deliberately harsher-than-real triple-cargo load — so the budget tolerates ~24 s of cumulative starvation while an extreme-burst reader parking more than ~24 s of a sub-deadline test still fails it, and a parked reader exceeds ~300 breaks within the deadline). The drain-continuously property itself is unchanged; the stand-in and assertions keep their shape. (3) **supervisor tests** (chv-agent-core): four full-suite-only failure modes fixed. `fake_daemon_script` writes via a staging file + rename instead of opening the target for truncate — rewriting a path whose `#!` interpreter still holds a deny-write reference returned `ETXTBSY` on the write (recorded on #573); rename never opens the live inode. `wait_for_recorded_argv` treated an empty marker file as a recorded empty argv — but the fake daemons record via `echo "$1" > marker`, which creates and truncates before writing, so under load the poll could return `""` and fail the caller's assert (captured: `left: ""`); an empty read is now "not ready yet". The two pass-through crash-loop tests (`stord` and `nwd` variants) asserted the crashed daemon unhealthy in one shot — under load the just-exec'd crash script is momentarily alive at the check (`try_wait` → running); both now poll to unhealthy with a 10 s bound. And `start_daemon`'s spawn now retries on `ExecutableFileBusy` (5 attempts with ≤50 ms backoff, ≤200 ms total, with a warn) — `execve` returns ETXTBSY when the executable is momentarily open for writing, observed on the supervisor's own spawn under load (captured twice with full error payloads), and the same window exists in production (a package manager mid-write on a daemon binary while the supervisor respawns it); a transient mid-replace is not a daemon-start failure, and a permanently-broken binary never yields ETXTBSY so the retry cannot mask a real failure. The retry is pinned by a deterministic test (script held write-open inside the retry window; first attempt must fail and warn, a later attempt must succeed), and a persistent mid-replace logs an explicit retry-exhaustion warn before the spawn error is returned. All test-side modes were reproduced under full-workspace load and captured with full panic/error output before fixing. All 101 chv-agent-runtime-ch and 299 chv-agent-core tests green in isolation; per-test isolation loops clean. Refs #573.
- **control plane + agent (migration convergence guard — #582, pre-existing, default mode included)**: `wait_for_convergence` no longer declares disk convergence on the first 5 s status poll of any migration. The dirty-threshold check used to be a bare `dirty_remaining <= threshold` — but `dirty_blocks_remaining` is 0 until stord's first dirty-sync round snapshots the bitmap (and the migration row is created with 0), so the check was vacuously true while bulk copy was still running: the CP proceeded to the memory phase while disks were still transferring, the remaining transfer ran under the memory phase's timeout budget, and (in the pause handshake) the VM stayed paused for the remainder of the disk transfer. The check now requires **`convergence_round >= 1`** — stord sets the round to 1 at the top of dirty-sync round 1, before any dirty count exists, so round 0 means bulk copy has not finished (a Completed task always passes through at least round 1). **Diskless VMs** — which skip the disk loop and never run a dirty round — now converge on the agent-reported `MemoryMigration` phase (pre-fix they converged only via the vacuous check). Making the guard real exposed three latent problems fixed in the same change: (1) the **stall detector was keyed on byte movement**, but stord's `bytes_transferred` only accumulates dirty re-send bytes — it freezes at 0 through bulk copy, so the detector would have false-fired ~65 s into any legitimate bulk copy; it is re-keyed to row freshness (a row un-updated for 90 s — the agent reports every ~5 s — means the agent stopped reporting); (2) the **dirty-sync caps** (round cap / poll cap) were gated on nothing and ERRORED — they are now gated on `round >= 1`, count only dirty-sync poll time (bulk-copy polls excluded), and PROCEED to the memory phase, matching stord's own forced cutover at MAX_DIRTY_ROUNDS (the sender moves to final sync there, it does not fail; erroring would have rolled back migrations stord was completing via forced cutover); (3) the **agent's migration telemetry never reached the CP during a stable connection** — the progress reporter only enqueued into the cache's pending queue, which was drained solely on (re)connect, so the CP's migration row never updated at all (this also stranded the agent's MemoryMigration/Completed phase reports, meaning the memory-phase wait could never observe completion on a stable connection; the vacuous convergence check masked the whole thing). The agent daemon now drains the pending queue on every 5 s tick while connected. The formerly separate bytes-based convergence check was removed (its round-0 case was exactly the vacuous window, and its bytes model never matched stord's semantics). **Disclosed residual, pinned by a boundary test**: in multi-volume skew — an early volume converged (round >= 1, dirty 0) while a later volume is still in bulk copy — convergence is declared early through either of two triggers: the max-dirty signal is 0 (the round-based check passes), or in default mode the agent's `MemoryMigration` report at the early volume's final-sync pause (the phase-based check passes); the row cannot express that state today (stord's `bytes_transferred` excludes bulk bytes; the agent's phase vocabulary has no "all volumes finished bulk" value). The migration still completes correctly (the final sync waits for every volume); the cost is that the memory phase's timeout budget starts early. Closing it needs a telemetry contract change (recorded in the adoption record). **Upgrade note**: the CP-side freshness check and the agent-side queue drain are causally coupled — deploy them together or the agent first; a new CP with a pre-fix agent never sees refreshed migration rows over a stable connection and would roll back every ConvergingDisk migration at the 90 s freshness bound. Pinned by six default-mode regression tests driving `wait_for_convergence` directly against controlled migration rows with truthful stord value models, each behavior **sabotage-verified** (round guard disabled → the pre-telemetry window converges and the test fails; freshness check disabled → the stale-row test times out; cap flipped back to an error → the round-cap test fails; phase signal disabled → the diskless test times out; freshness check disabled → the isolated dirty-sync stale-row variant times out), plus four agent-side tests pinning the per-tick drain contract (queued migration progress delivered — content asserted — plus the empty-queue no-op: client kept, nothing dispatched, no cache write; dispatch failure → client dropped, failure recorded, message re-queued; dispatch happens OUTSIDE the cache lock — a stalled control plane cannot starve the migration reporter's enqueue or the agent-server handlers, and a mid-drain enqueue survives the commit; a stalled dispatch is deadline-bounded (10 s per dispatch, shrunk in the test) so a hung-but-established connection becomes a connectivity failure and a client drop instead of wedging the agent tick loop) — also sabotage-verified (no-op drain fails the delivery tests; a lock held across the dispatch fails the lock-scope test; an ignored deadline fails the timeout test). The dedicated reconnect-time flush — which held the cache lock across unbounded dispatch — is subsumed by the per-tick drain (same tick, outside the lock, deadline-bounded), and the fresh-connect backlog flush now routes through the same drain. The client-side `ControlPlaneClient::flush_pending_messages` — whose only production caller was the removed reconnect flush, and whose loop is subsumed by the drain — is deleted along with its test; `docs/ARCHITECTURE.md` and `docs/GAP_ANALYSIS.md` now describe the drain as the outbox implementation. All 270 chv-controlplane-service and 298 chv-agent-core tests green. This lands the last #582 item — the tracker's WebUI toggle (#585) and echo guard (#584) landed earlier today. Refs #582.
- **stord (migration status/resume residue — #582, the #578 review follow-ups)**: two small correctness-of-observability fixes in the disk-migration task lifecycle. (1) **A completed task no longer reports a pending VM pause**: the sender set `needs_vm_pause = true` when requesting the pause handshake and never cleared it, so `GetDiskMigrationStatus` kept answering `needs_vm_pause: true` forever on a `Completed` migration — the flag now clears at **every** terminal transition — completion and every failure path (`mark_failed` plus every inline `Failed` set in the sender, including the canary fail-fast), so no terminal task ever reports a pending pause (no pause wait is pending; the VM stays paused until the agent's memory-migration flow resumes it, or is resumed by the agent's failure handling). Pinned at all four e2e completion sites, the status response in the new resume test, and a failure-path e2e site. (2) **A `ResumeDiskMigration` racing completion is a benign no-op, not an error**: the pause channel's receiver lives exactly as long as the spawned sender future, so once a migration finishes the channel is closed and the resume's watch send fails — previously that errored the RPC with `internal: channel closed`, and a caller doing resume-all (the agent's shape) would have treated a *succeeded* migration as failed. The handler now checks the task state on a failed send and answers OK for terminal tasks (`Completed`/`Failed`, with an info log); a failed send on a non-terminal task still errors loudly. Every non-panic exit of the sender future sets a terminal phase before dropping the channel receiver, so the check is race-free (a panicking future skips the marking; that resume errors, exactly as before the fix). Pinned end-to-end through the real handlers (`resume_after_completion_is_a_benign_noop`: trigger pause-first → latch an early resume → drive to `Completed` → resume again must answer OK); both pins verified to fail with their fixes sabotaged. Refs #582 (the tracker's other items — WebUI toggle, echo skew guard, CP convergence looseness — remain open).

### Added
- **BFF / control plane (durable audit log for privileged mutations — issue #658)**: every privileged BFF mutation now leaves a durable, append-only audit row. Emission is centralized in one middleware wrapped around the `/v1` surface, so handlers cannot forget to call it: the middleware classifies the request, runs it, and writes exactly one row with the final HTTP status — including failed 4xx/5xx attempts and 401/403 role/auth denials. It wraps the role and CSRF middlewares and sits inside the correlation middleware, so a denied request records the verified credential's real actor (or the explicit literal `anonymous` marker when no credential validated) plus the correlation id. **Store**: migration `0064_audit_log.sql` adds `audit_log` (server-minted `audit_id`, `occurred_at_ms`, `actor_id`/`actor_username`/`actor_role`, `action`, `method`/`path`, `resource_kind`/`resource_id`, `outcome` (`success`|`failed`|`denied`), `status_code`, `correlation_id`, `operation_id`, `source_ip`, redacted `metadata` JSON) with indexes on time, actor, username, action, resource, and outcome. There is deliberately no foreign key to `users`: deleting an account must not erase the evidence of its privileged actions. **Scope**: any non-safe method under `/v1` is audited unless it is an explicitly read-shaped POST (the house filter/query endpoints, `POST /v1/audit-log`, `POST /v1/audit-log/export`, monitoring reads); `/v1/auth/*` is excluded because those routes are self-service credential operations carrying secrets in their bodies; unknown future non-safe `/v1` paths fail closed into audit with a path-derived noun and `unknown` kind. **Redaction contract**: the middleware never reads a request body or query string into the row, never stores `Authorization`/`Cookie` headers, passwords, API tokens, JWTs, or S3 keys; `metadata` is built from a deliberate allowlist and currently contains only `auth_source`. **Admin API**: `POST /v1/audit-log` (filtered page: actor id-or-username, resource kind/id, action, outcome, inclusive `from_ms`/`to_ms`, `limit` 1..=500 default 100, `offset`; stable `(occurred_at_ms DESC, audit_id DESC)` order with `{items, count, total, limit, offset}`) and `POST /v1/audit-log/export` (same filters plus `format: "csv"|"json"`, bounded 1..=10,000 rows default 1,000 chronological; JSON carries `{items, count, total, truncated}`, CSV carries `x-audit-export-total`/`x-audit-export-truncated` headers and is RFC 4180 quoted with spreadsheet-formula neutralization). Both require the admin role and repeat `require_admin` in the handler as defense in depth; query/export are read-shaped and never append to the trail. **Retention**: `[audit] retention_days` defaults to a conservative 365 and `sweep_interval_secs` to 86400 (both validated; `retention_days = 0` and intervals below 60 s are rejected). The control plane runs an immediate sweep at startup and then a bounded periodic sweep, deleting only rows strictly older than `now - retention_days` (a row exactly at the cutoff survives); sweep failures are logged and leave prior rows in place, never blocking startup or requests. **Failure semantics (disclosed)**: the audit insert happens after the handler returns. If it fails, the BFF logs loudly at `error` with target `audit`; a 2xx/3xx mutation is replaced with HTTP 500 `AUDIT_LOG_WRITE_FAILED` rather than reported as success without a trail, while an already-4xx/5xx response is preserved. The mutation is not rolled back, there is no retry queue, and a crash between handler commit and audit insert can leave a mutation unrecorded — closing that window would require a shared transaction the current handler/store boundary does not provide. Tests: 8 BFF integration rows (`crates/chv-webui-bff/tests/audit_log.rs`) pin exactly one row per successful mutation, failed attempts, real-actor-then-anonymous denials, GETs and read-shaped POSTs not recorded, admin-only filtered/paginated query, export auth/filters, credential redaction, and retention-only-old-rows; 4 store-tier tests pin filtering, stable pagination, bounded chronological export, and exclusive-cutoff retention. Contract documented in [`docs/specs/component/audit-log.md`](docs/specs/component/audit-log.md). **Review follow-up (same PR, review round)**: the audit layer moved from inside `bff_router` to the OUTERMOST production router — `bff_router` is now a thin wrapper (routes+role+CSRF via a doc-hidden `bff_router_unaudited`, plus correlation → metrics → audit) and `admin_router_with_guest_agents` mounts the unaudited core and applies correlation + metrics + audit after fallback registration, so the CP's extra privileged surfaces (`/admin/*`, legacy `/api/v1/*`, `/internal/bootstrap-token`, the guest-agent browser routes `/v1/monitoring/agents/*`) and unmatched non-safe paths through the outer fallback are all audited exactly once (previously they bypassed the trail entirely); the classifier correspondingly covers those surfaces (fail-closed for unknown non-safe paths, `/api/v1/*` normalized onto the `/v1` table), audits `/v1/auth/change-password` and `/v1/auth/logout` (session-seizure evidence) while excluding only login (credential entry: password body, anonymous caller, brute-force volume belongs to auth rate limiting) and the machine-to-machine `/monitoring/v1/*` ingest transport. `source_ip` now reads the real transport peer on the TLS path too (`PeerInjectService` injects `ConnectInfo` alongside `TlsPeer`); `X-Forwarded-For` is a documented trusted-proxy-only fallback. Metrics moved OUTSIDE the audit layer (final status on the wire, including the audit 500 replacement) and now label the histogram by axum's `MatchedPath` route template, never the raw URI: matched routes are bounded by the route table, API-prefixed unmatched probes (`/v1/`, `/api/`, `/admin/`, `/internal/`) collapse to the single constant `__unmatched__` label, and non-API paths (static tree, health probes, scrapes) are skipped — attacker-chosen 404 segments cannot mint histogram series. A dedicated `chv_bff_audit_write_failures_total` counter plus a `request_id` field in the 500 `AUDIT_LOG_WRITE_FAILED` body make an audit-store outage visible and traceable. The audit middleware now shares its credential decode with the `BearerToken` extractor via a server-side-only `VerifiedAuth` extension (attribution cannot drift from authorization; one decode/`last_used_at` touch per mutating request). Client-controlled identifiers (`operation_id`, correlation id) are capped at 128 chars and `audit_id` widened to 128 random bits. Retention deletion is batched (5,000-row bounded statements, oldest first) so a large sweep cannot hold the SQLite write lock and 500 successful mutations, and a new `[audit] max_rows` (default 1,000,000; validated 1_000..=1_000_000_000_000) hard cap prunes the table to its newest rows after every age sweep — an anonymous-denial flood can no longer grow the database without bound; the prune computes the `max_rows`-th newest `(occurred_at_ms, audit_id)` cutoff ONCE and batch-deletes strictly below it (deterministic tie-break; total work proportional to the overflow), `retention_days` gains a ≤ 36,500 overflow guard, and path-derived audit fields (`path`, `action`, `resource_kind`, `resource_id`) are capped at 256 chars before insert. Query/export responses carry `Cache-Control: no-store`, and CSV formula neutralization now also covers leading-whitespace-then-trigger fields. Tests added: a full-production-router regression row in `chv-controlplane-service` (unknown non-safe `/v1` POST through the production fallback, `/admin/migrations/:id/cancel`, `/internal/bootstrap-token` with injected loopback `ConnectInfo`, disabled-arm `/v1/monitoring/agents/revoke`, exactly-one-row routed BFF mutation, GET `/health` unrecorded), BFF integration rows for change-password/logout audited + login excluded, CSRF-415 recorded, identifier and path-field caps, cloud-init render not recorded, and the audit-write-failure 500 carrying the correlation id; store rows for batched retention, single-cutoff prune batching, and the `audit_id` tie-break; metrics unit rows for matched-route templates, unmatched-probe collapse, UUID/hex sanitization, and cardinality. (#658)
- **monitoring (bounded history + ingest + honest UI — #602, gate G2, PR-2 of the native monitoring campaign)**: the full PR-2 vertical — versioned node metric batch ingest with durable dedup, the isolated `monitoring.db` store with rollups and retention, the authenticated BFF v1 read API, and the honest WebUI charts that replace every fabricated metric surface. **The wire** (`proto/controlplane`): `MonitoringService.IngestNodeMetricBatch` on the existing authenticated agent channel — a node-labeled batch (schema 1, `boot_id` + `sequence` + ≤512 contract-v1 samples) answered by a typed outcome string, never a bare gRPC error (`accepted` / `duplicate` / `replay_conflict` / `invalid_batch` / `batch_too_large` / `unsupported_metric` / `rate_limited` / `ingestion_unavailable`), so the agent can act on each outcome class (advance the sequence only on durable commits; regenerate identity on replay conflicts; back off on rate limits) without parsing error text. Source node identity is enforced against the authenticated sender; VM sample targets must be currently observed on that node (`vm_observed_state.node_id`, matching incarnation) or the batch is rejected — fail-closed, no auto-created node records. **The store** (`chv-monitoring-store`, 22 tests + migrations): a separate SQLite database (default `sqlite:///var/lib/chv/monitoring/monitoring.db`, own pool and migrations — the operational `chv.db` is untouched) with exact-integer counters as decimal strings (JSON-safe beyond 2^53), bounded series/dimension dictionaries, durable `sender+boot_id+sequence` dedup with replay-conflict detection (sequence regression ⇒ `replay_conflict`, never silent drop or overwrite), idempotent raw/5m/1h rollups with reset-safe epoch-fenced counter deltas, retention (raw 48 h, 5m 30 d, 1h 180 d), a 2 GiB size budget with oldest-first eviction, per-target series caps, a periodic maintenance worker (rollups, retention, WAL checkpoint), and a statvfs **headroom floor** (256 MiB default): a full filesystem degrades ingest to `ingestion_unavailable` with a headroom-flavored health reason and auto-recovers — monitoring stops itself before it can fill a disk VM lifecycle depends on (a separate file on the same filesystem is explicitly not isolation, per ADR-027; pinned by `disk_full_degrades_monitoring_but_not_lifecycle`, which proves the operational store keeps accepting state-report writes while degraded). **The control plane** (`chv-controlplane-service`): the ingest service behind the RPC — envelope/registry/quality validation before any write, per-sender rate cap (default 20 batches/min), and durable-only ACKs; a failed store is a typed outcome plus a health degrade, never a 500 and never a false ACK. **The agent** (`cmd/chv-agent/src/monitoring.rs`): `VmSampleSource` produces honest VM samples from the G1-repaired counters (CPU rate only when a real interval exists — `insufficient_samples` otherwise, never zero; host-accounted VMM RSS; per-device disk/net counters fenced by `(boot_id, identity_epoch)` — no epoch ⇒ no counter sample, ever), and the batch sender (15 s cadence, ≤512-sample chunks) ships latest samples over a **dedicated** control-plane client with its own channel and exponential backoff — manager backpressure can never pause reconciliation; unknown-fate transport failures retry the same sequence and let CP dedup arbitrate. `VmCounters` (`chv-hypervisor-api`) now carries per-device maps keyed by VMM device ids, `cpu_percent_measured`/`memory_measured` flags, and the `counter_epoch` fence (the legacy flattening-to-0 stays only on the `VmStateReport` transport); the sampler gained a cadence split (VM 10 s, provider 15 s as strides over the 5 s base). **The read API** (`chv-webui-bff`, viewer router, 6 route tests over a real store): `GET /v1/monitoring/catalog|health` and `POST /v1/monitoring/overview|current|history` — typed 400s (`unknown_metric`, `unsupported_source`, `invalid_range`, `query_too_large`), 503 `MONITORING_UNAVAILABLE` that **never** means node/VM failure (catalog and health answer even while degraded; `/v1/health` gains a `monitoring` line that never flips the overall status), point/target ceilings, a requested-but-uncollected metric answered with a synthesized absence envelope (`points: []`, reason `not_collected`, source null — never zeros), and counter `integer_value` always serialized as a decimal string. **The UI** (391 vitest tests, 12 new): a typed BFF client (`lib/bff/monitoring.ts`) and unit-true formatting (`lib/monitoring/format.ts` — binary bytes, ratio-as-percent, cores, counter rates over each point's own window, ages, source/quality/absence labels; missing renders '—', never 0); `TargetMonitoringPanel` + `MetricChart` on node detail (CPU ratio, load, memory, swap, fs, per-interface net, per-device block) and the VM metrics tab (cores used, capacity ratio, host-accounted memory, guest-available with its honest not-collected state, per-device block/net) with **1h/6h/24h/7d/30d view selection**, source/age/coverage labels, unit badges, gaps (never interpolation) for non-valid points, and four distinct states (loading / degraded-503 with explicit "not a problem with this node/VM" copy / request error / no data); `MonitoringHealthCard` on the overview rail (operational/degraded/unreachable, last-ingest age, batch counters, headroom). **Fabrication removed**: `NodeHealthDashboard` deleted (its `Math.random` synthetic CPU sparklines were the campaign's motivating defect) along with the unreachable observability page's invented "Live Telemetry Sequence" dashboard (fake Prometheus/OTel gateway panel, "API response < 5ms", "bus saturation", "observation depth 5.0s") and the node page's "CPU Pressure"/"Memory Entropy"/"IOPS Density" relabelings of real spec values. **Docs**: operator runbook (`docs/runbooks/monitoring-store.md` — retention tuning, disk-headroom degradation, store reset, monitoring-disabled operation) and the real-host G2 evidence record (`docs/evidence/native-monitoring/g2/` — the production create→sample→ingest→query path on the qualified v53.0 pin: honest `insufficient_samples` first CPU observation, 1.256 cores measured on the second, the exact G0b disk base, same-epoch counter fencing, both batches durably accepted and read back; plus the disk-full trigger and the REST-creation qcow2/extension-mismatch finding recorded as follow-up). Gate **G2 PASS**. Refs #602.
- **monitoring (`chv-monitoring-core` crate + bounded node sampler — #602, gate G1, the native monitoring campaign's foundation)**: a new workspace crate implementing the v1 metric contract's data model and the agent-side sampling machinery, plus the first live consumer. **The crate** (`crates/chv-monitoring-core`, 59 tests): (1) *model* — the contract-v1 `Sample` (schema 1, target, source, kind, unit, quality, bounded dimensions ≤4 with 64/128-byte limits, `boot_id`/`identity_epoch` counter epochs) behind a validating `SampleBuilder` — unknown metrics, disallowed sources, values on non-valid quality, non-finite or negative/fractional counters, and **counters without epoch fields** are construction errors, so missing data can never be encoded as zero and a cross-boot subtraction can never be constructed; (2) *registry* — the complete v1 metric allowlist (node CPU/load/memory/swap/PSI/fs/net/block, VM CPU/memory/block/net, guest and check metrics declared-but-not-yet-produced) with per-metric source and dimension declarations; (3) *delta* — boot-epoch-scoped counter deltas where non-monotonic readings and epoch changes are **resets that emit no rate** (G0b: a restarted VMM's counters start at a new per-process base, not zero); (4) *vmm_counters* — the pinned v53.0 flat-device-map parser, G0b-fixture-tested, with the u64::MAX and *truncated* (`1844674407370955`) no-data sentinels classified as latency **groups** (a lone avg cannot be classified without its min/max) and device sums that are unavailable — never partial — when any device lacks a field; (5) *node_os* — the retained-snapshot sysinfo collector (see the Fixed entry for the since-boot-average defect it kills); (6) *process_probe* — `/proc/<pid>/stat` + `VmRSS` readers with configurable proc roots for hermetic tests (start-ticks identity epochs); (7) *cgroup* — read-only cgroup v2 probes (`cpu.stat`, `memory.current`) behind an explicit pid/start-ticks/boot-id fence — unprovable ownership is `Unsupported`, never a guessed process (shipped for future per-VM cgroups; production VM CPU/memory use the `vmm` process-stat arm, honestly labeled); (8) *sampler* — the bounded periodic loop (per-source timeouts, bounded VM fan-out, a bounded sink that drops-and-counts instead of blocking) with health counters carrying no VM identifiers; (9) *proc_net* — per-interface (`/proc/net/dev`, `lo` excluded) and per-block-device (`/proc/diskstats`, loop/ram excluded, 512-byte sector ABI) counters, labeled, never blindly summed. **The agent wiring** (`cmd/chv-agent/src/monitoring.rs`): one independent bounded sampling task (default 5 s cadence, the native spec's light-node-metrics timer) producing contract samples for the full node surface into a bounded latest-sample store (PR-2's ingest source), with sampler health on `/metrics` (`chv_agent_monitoring_sampling_*`: cycles, failures, timeouts, VM collection failures, dropped samples, last-cycle duration, last-success unix ms — global labels only, absent rather than zeroed before the sampler spawns). VM samples deliberately still ride the repaired `VmStateReport` transport this PR — moving VM collection behind the sampler + ingest is PR-2's scope (no double sampling). stord/nwd provider sources are honestly unwired: stord exposes volume *health* (not a v1 registry metric) and neither daemon exposes attributable capacity/throughput. **Contract/spec amendments (evidence-backed, G1)**: `vm.cpu.cores_used` and `vm.memory.host_accounted_bytes` gain documented `vmm` process-stat arms (the qualified pin's `vm.counters` exposes no CPU counter and no per-VM cgroup exists today — G0b/G1 evidence); the native spec's VM CPU/memory source rows are updated to the implemented truth. Refs #602.
- **WebUI (pause-first migrate toggle — #582)**: the migrate modal now exposes the pause-first (stop-the-world) opt-in as a checkbox — the mode is reachable from every surface (UI, API, chvctl). Honesty requirements: the modal's description switches from "the VM will remain running during the migration" to the stop-the-world wording when checked, and a warning callout states the real cost — downtime equals the full disk and memory transfer, the VM unreachable for the entire migration, intended only for workloads whose write pattern cannot tolerate live migration. Default remains unchecked (live migration). Threaded through the vm-mutate migrate action's `pause_first` JSON field (the BFF hop landed with #578; the BFF still rejects non-bool values with a 400). The toggle resets to unchecked each time the modal opens. The warning callout is `role="alert"` and wired to the checkbox via `aria-describedby` when visible. Pinned by five component tests (`VmMigrateModal.test.ts`): default-unchecked with live-migration description, warning + description swap on toggle, `onmigrate` receiving `pauseFirst=false`/`true` respectively, and reset-on-reopen — the threading and reset pins both sabotage-verified (hardcoded `false` fails the true-case test; removing the reset line fails the reopen test). `svelte-check` 0 errors/0 warnings, full vitest suite (379 tests) and production build green. Docs: adoption record boundary retitled "WebUI — landed"; protocol spec threading list gains the WebUI hop; the BFF handler's stale "not exposed in the WebUI yet" comment updated. Refs #582.
- **agent/stord (pause-first T=0 skew guard — #582)**: `TriggerDiskMigrationResponse` now echoes the `pause_first` mode stord will actually run (new field 3), and the agent **fails closed at trigger time** when a pause-first request comes back without the echo. A stord that predates the field drops the unknown request field (proto3) and would silently run the default quiescent-assumed path — the operator's stop-the-world opt-in ignored, migration proceeding live against a running VM. The error names the skew (verbatim: `pause_first migration requested but stord did not echo the mode back — stord version skew (stord predates the pause-first contract); refusing to migrate without VM-pause coordination`). The guard is one-directional: default-mode requests never require an echo, so a skewed stord still serves them. Trigger error paths answer `pause_first: false` (no migration started, no mode to echo). Pinned by: the agent-side mock test `stord_trigger_disk_migration_fails_closed_on_missing_pause_first_echo` (skewed-stord mock: OK result, no echo → `BackendUnavailable` naming the skew; default-mode request against the same mock succeeds; the captured request proves the flag was on the wire, so the guard discriminates on the echo), the e2e echo assertions at both handler-triggered sites, and the updated wire-pin test — all sabotage-verified (guard disabled → guard test fails with `expect_err`; echo disabled → both e2e pins fail). Docs: the adoption record's version-skew boundary is retitled "guard landed"; the disk-migration protocol spec documents the echo contract. Refs #582.
- **Storage / agent / control plane / BFF / chvctl (pause-first migration mode — issue #394, Option C of the adopted ruling, the follow-up that closes the issue)**: the opt-in stop-the-world disk-migration mode — the operator-facing answer to #394's quiescent-source contract. Where Option A (the write canary, #571) made a concurrent-write migration fail *fast*, pause-first makes it *succeed correctly*: the VM is paused **before any source byte is read**, so the entire transfer runs against a provably quiescent source and is **correct by construction for any write pattern** — the canary becomes a tripwire for non-VM writers, the dirty rounds converge trivially, and the #392 finalize digest verifies instead of catching loss. The cost is the point: downtime equal to the full disk+memory transfer, so the mode is opt-in everywhere, and the flag-absent operator flow is behaviorally identical to today's quiescent-assumed contract — same migration semantics, same destination bytes (two intentional deltas are disclosed below: chvctl now always sends an explicit `pause_first: false`, and the pause-signal latching fix). **The stord behavior** (`chv-stord-core/src/migration/sender.rs`): with `pause_first` set, the VM-pause handshake — unchanged in mechanism — runs before the canary baseline and bulk copy: the task enters the new `PausedPreCopy` phase (observable via `GetDiskMigrationStatus` with `needs_vm_pause = true` and zero bytes transferred), the sender blocks on the task's pause channel until `ResumeDiskMigration{vm_paused: true}`, and only then samples the baseline (so the canary's covered window is exactly the quiesced transfer) and starts copying. At the pre-pause gate the handshake is already satisfied (the VM has been paused since before bulk copy) and the sender transitions to `PausedFinalSync` for observability, then proceeds to `FinalSync` without waiting. **Fail-closed at the mode boundary, disclosed**: pause-first without a migration task attached (no pause coordination channel) is rejected with `failed_precondition` **before connecting** — an operator who asked for the pause must never get a silent degradation to quiescent-assumed semantics, which would reintroduce exactly the #394 failure mode this mode exists to close. **Pause-signal latching fix (rides along, disclosed)**: the stord trigger handler now holds the task's pause-channel receiver open for the spawned sender's lifetime — previously the receiver was dropped when the handler returned, so a `ResumeDiskMigration` arriving while the sender was still connecting (not yet subscribed at a pause gate) hit a closed watch channel, the resume errored, and the agent's resume-all loop **aborted the whole migration**. Pause-first makes that window near-deterministic for multi-volume VMs (the resume fires when the first volume requests the pause while siblings are still connecting); the same staggered shape existed latently in the default mode's final-sync pause. With the receiver held, the signal latches and a late-subscribing sender observes the pause already signaled. Pinned by a regression test driven through the real `TriggerDiskMigration` handler against a silent destination (verified to fail without the fix). **The contract**: `TriggerDiskMigrationRequest.pause_first` + the `PAUSED_PRE_COPY` status phase (`proto/node/chv-stord-api.proto`), and `MigrationConfig.pause_first` on `MigrateVmRequest` (`proto/controlplane/control-plane-node.proto`) — the first `MigrationConfig` field the agent actually reads; the tuning fields remain defaults-only (0 = use stord's defaults), unchanged. **The correlation-id carry (disclosed)**: the CP lifecycle handler journals a `MigrateVm` operation with `source=/dest=` in the correlation_id and the orchestrator rebuilds the config from that string — the flag therefore rides the correlation_id as an optional `pause_first=true` key (anything else means false), the only carrier from the RPC to the migration state machine; dropping it there would have silently downgraded the mode. **The agent** (`chv-agent-core`): the disk-precopy poll handles `PausedPreCopy` with the same pause-and-resume handshake as `PausedFinalSync`; progress during a pause-first pause stays in the disk phase (`MIGRATION_PHASE_PRECOPY_DISK`) instead of falsely claiming the memory phase; the VM stays paused through disk and memory migration and resumes on the destination — the identical resume contract the default mode already had at its final-sync pause, only the pause's position moved. **The operator surface**: the BFF vm-mutate migrate action accepts an optional `pause_first` JSON field (defaults false; a *present* non-bool value is rejected 400 rather than coerced — a quoted `"true"` silently downgrading to quiescent-assumed would be the same "asked for the pause, didn't get it" failure the mode exists to prevent), and `chvctl migrate start --pause-first` / `chvctl vm migrate --pause-first` set it. The CP's internal `MigrationConfig` wrapper round-trips the flag losslessly (`from_proto`/`to_proto`). **Boundaries, disclosed**: the WebUI does not expose the toggle (API/chvctl only — the UI surface is recorded follow-up work); the fail-closed posture is within-version only (a pre-`pause_first` stord silently ignores the field — agent and stord are co-deployed node daemons, and an echo-based T=0 check was considered and deferred); the CP's `wait_for_convergence` has a pre-existing looseness (declares convergence on `dirty_remaining <= threshold` without a bytes/phase guard — fires on the first poll of any migration, default mode included) that pause-first makes more visible but does not change. Tests: `migration_e2e.rs::pause_first_pauses_before_bulk_copy` (the pause arrives in `PausedPreCopy` with zero bytes transferred and zero rounds, the sender stays blocked through a wide window with zero bytes asserted on the state, completes with the digest verified, and a write landing during the blocked window is pre-baseline — legitimately transferred, pinned by the destination bytes); `migration_e2e.rs::pause_signal_latches_for_senders_not_yet_at_their_gate` (the latch fix through the real handler); `sender::tests::pause_first_without_task_fails_closed_before_connecting`; the agent poll test `paused_pre_copy_drives_pause_handshake_and_reports_disk_phase`; the chvctl contract row `vm_migrate_pause_first_row` pinning the CLI flag → mutate body → BFF handler → mutation-service thread; the BFF route rows `vm_migrate_pause_first.rs` (non-bool `pause_first` rejected 400 with zero mutation-service calls, a well-typed bool forwarding with the flag set, an absent field forwarding as the default mode); the CP correlation-id parse tests including `test_migration_config_pause_first_from_correlation_id`. Adoption record: [`docs/design/issue-394-write-canary.md`](docs/design/issue-394-write-canary.md) §5. Closes #394.
- **stord (storage migration write canary — issue #394, Option A of the adopted ruling, fail fast)**: concurrent-write migration now fails **early with a distinct, diagnosable error** instead of late with a wasted transfer. The state correction the ruling adopted: since #392, a concurrent-write migration was already **loud, not silent** — the post-pause full-volume SHA-256 finalize digest catches any write the destination missed and fails the task `data_loss` with the VM best-effort resumed — but only after transferring the entire volume and running two O(volume) digest passes of downtime-adjacent work (the issue's surviving substance, "fail late"). The canary closes that: **the sender samples a stat fingerprint (mtime/ctime/size — `atime` deliberately excluded, the sender's own reads must not trip it) of the source's backing store immediately before bulk copy and re-checks it at every dirty-round boundary and at the pre-pause gate**. Any change means the source was written during the migration — writes the dirty bitmap provably cannot account for, because the bitmap is stord-private state marked only by the backend's `write_block`, whose only product caller is the migration *receiver* on the destination, and the plan §2.2 write interception was never implemented — so the migration fails immediately with `failed_precondition` carrying the distinct **`source_modified_during_migration`** token, *before* the VM is ever paused (no resume needed; the agent's status poll sees the Failed phase and resumes-if-paused as usual) and *before* the finalize digest is computed (the task's empty `finalize_volume_digest` is the observable proof the failure was early). `write(2)` updates a regular file's mtime/ctime through **any** descriptor — the hypervisor's included — so on the file-backed local backend this is a reliable tripwire for *whether* the source moved; it deliberately claims nothing about *where*, which stays the finalize digest's job. **Backend capability, honestly declared**: the probe is a new `StorageBackend::write_canary_probe` trait method returning a `WriteCanaryFingerprint` with its `WriteCanaryCapability` — `FileStat` (local backend: implemented) or `Unavailable` (LVM/iSCSI block devices — data writes do not update the device node's timestamps; Ceph RADOS — no local path to stat; default trait implementation). On `Unavailable` the sender proceeds exactly as before (fail-late at the digest, a warn log records the reason) — the canary is a latency-of-failure optimization layered in front of the digest, not a correctness gate of its own. **The residual window is unchanged and disclosed**: the canary's last check is the pre-pause gate, so a write landing between the gate and the pause completing is beyond the canary's reach by design — and remains fail-closed via the post-pause digest (pinned by a new e2e test proving that exact layering: same-window write ⇒ `data_loss` at finalize, digest non-empty, versus the canary path's empty digest); symmetrically, a write landing *before* the baseline (between trigger and the ready handshake) sits in a not-yet-read block, rides bulk copy, and legitimately converges — the baseline is sampled before the first source read, so the covered window is exactly the transfer window. The dead-interception machinery is now labeled as what it is in the trait and backend docs (#394 R1: the dirty rounds are protocol machinery for stord-visible writes, not live-migration support — in production nothing calls `write_block` on a source during migration). **Test surface**: the former `dirty_rounds_transfer_concurrent_writes` e2e — whose concurrent-writer shape was test-only theater for a production-impossible path (a stord-visible source write during migration) — is rewritten as `dirty_rounds_converge_preseeded_writes` (pre-seeded dirty blocks before the baseline, same round-protocol coverage); new e2e `concurrent_source_write_fails_fast` (an out-of-band in-place write during bulk copy — the guest-shaped path the bitmap cannot see — fails `failed_precondition` with the token, VM never paused, digest never computed) and `source_write_during_pause_window_fails_at_finalize_digest` (the residual-window layering above); unit tests pin the compare logic (no-op when unavailable, pass when unchanged, trip on mtime and on size-only movement, task marked Failed with the token) and the local probe (FileStat reported, an out-of-band in-place write trips it, re-probe stable, foreign handles rejected — never a silent Unavailable). The `Box<dyn StorageBackend>` blanket impl delegates the probe so a boxed local backend keeps its canary. Docs: the disk-migration protocol spec's claimed/not-claimed section gains the canary paragraph plus the baseline/round/gate call-site notes and an implementation-status row; the M4.6 evidence record's test-name reference is updated with a dated note (its quiescent-only qualification boundary is unchanged — DP5 kept as-is under A). Option C (pause-first opt-in mode) is ruled a tight follow-up PR — the issue stays open until it lands (that PR closes); Options B (post-pause diff sweep) and D (dm-snapshot COW) are parked with recorded triggers (B when a tenant-facing live-migration requirement lands; D when bounded downtime is required). Refs #394.
- **Firewall boundary (network policy baseline + dispatch fencing — issue #355, PR 3 of the adopted decomposition, DP4 + DP5 + DP7)**: the ruled DP4 semantics land — `[]` (and a never-set ruleset) stop meaning "no policy" and start meaning "no *user* rules": the boundary is **baseline + default-deny**, never a bare default-deny (the #360 cutoff, which would cut a rule-less network's guests off entirely, including DHCP) and never an unfiltered skip (the pre-DP4 behavior). **The baseline** (`chv_common::firewall::baseline_policy_json()`): DHCP (UDP 67/68, both directions — belt-and-suspenders alongside conntrack, which tracks the initial `0.0.0.0:68 → 255.255.255.255:67` broadcast least reliably) and DNS (UDP/TCP 53 inbound; replies ride the engine's established/related head rule); everything else inside the CHV traffic boundary stays default-deny. Vocabulary disclosure: the rule language has no destination CIDR and the nwd engine is unchanged (§7), so the allows are port-scoped on CHV-owned interfaces — a guest may also reach a non-gateway DNS resolver on port 53. **Resolved at three producer sites**: the orchestrator's dispatch arm (empty/never-set rulesets dispatch the baseline instead of no-op'ing — replaces the #360 filter), the agent's carrier handler (belt-and-suspenders for direct RPC callers), and the Core executor's attach path (never-set, blank, and `[]` snapshots all apply the baseline before the NIC attaches — rule-less networks get a filtered boundary at materialization, the issue's (a) half). The orchestrator's VM-spec assembly stopped filtering empty rulesets: `[]` rides the spec as-is and the attach path resolves it. **DP5 (clear semantics)**: the BFF's clear summary now names the truth — "cleared to the baseline (DHCP/DNS/conntrack allowed, default-deny otherwise)" — a cleared network is a live, filtered network, not a teardown and not the pre-baseline stale-policy residual. **DP7 (dispatch fencing)**: the agent keeps a per-network last-APPLIED generation fence (`AgentServer::network_policy_fence`, in-memory) — a dispatch whose `meta.desired_state_version` parses BELOW the recorded generation is an idempotent no-op Ack, so an out-of-order fan-out result or an older operation's retry can never regress a newer policy; the generation is compared NUMERICALLY (never string-wise — "9" sorts above "10" lexicographically), a non-numeric version fails closed with `invalid_argument`, and the fence advances ONLY on a successful nwd apply (a refused generation never blocks an older one that still matches the last applied state) and MONOTONICALLY (strictly-bigger only, under the lock — concurrent dispatches to the same network both reading the old mark cannot regress the high-water mark). The attach path needs no fence by construction (the spec assembly reads the current NDS ruleset at dispatch time). **Unchanged, disclosed**: the legacy `apply_network_desired_state` and reconcile paths keep the #360 skip (design §6); the attach path still calls the unchecked nwd variant, so a semantic refusal there is swallowed (the follow-up flagged in PR 1 — a refused baseline leaves the network exactly as unfiltered as the pre-DP4 skip did); a missing/tombstoned NDS row on dispatch remains a no-op Succeeded. **End-to-end contract row, proven as a byte-identity chain across the mock tiers**: BFF tests pin payload → NDS bytes + journaled generation; orchestrator tests pin NDS bytes → RPC `policy_json` verbatim (baseline for `[]`) + generation riding the request + the op reaching Succeeded; agent tests pin RPC bytes → nwd `set_firewall_policy_checked` bytes verbatim with the fence no-op'ing stale generations; runtime-ch tests pin the attach-time baseline application before the NIC attaches. The real-host leg (nft chains changed on a live node) is the M4.4 successor qualification run's Leg B, whose task-surface detection and tick-paced warn already landed. Tests: the baseline's engine-vocabulary pin (the M4.4 N7 class, in chv-common); the attach-time baseline pin (4 no-user-rules snapshot shapes, one application each, constant content-derived version); the carrier's DP4 pin (empty ruleset → the shared baseline verbatim at nwd); three DP7 pins (stale generations no-op — including the numeric-vs-lexicographic discriminator "9" after "10"; a failed apply does not advance the fence; non-numeric generations fail closed); the orchestrator's empty-ruleset arm pin (baseline dispatched verbatim with the generation riding the request, op Succeeded); and the BFF clear-summary pin (DP5). Refs #355.
- **BFF (network policy journaling route — issue #355, PR 2 of the adopted decomposition, DP1 + DP6)**: `POST /v1/networks/update` — the first producer of the PR 1 `UpdateNetworkPolicy` dispatch carrier (#565), closing the route's original lie: a `firewall_rules` update was persisted to `network_desired_state` and answered HTTP 200 with a prose `policy_application` note while **nothing ever dispatched it to a node**. **Journaling (DP1, the CreateVolume precedent)**: when the request carries `firewall_rules`, the route journals an `Accepted` `UpdateNetworkPolicy` operation **in the same transaction** as the desired-state write — idempotency key `update-network-policy-{network_id}-{generation}` (per-generation, so every mutation mints its own task; a retried identical payload journals a fresh op that re-applies the same rules — idempotent in effect, disclosed), `resource_kind 'network'`, owner stamped (`requested_by`, the #386 discipline), the bumped `desired_generation` riding the row (the UPDATE now `RETURNING`s it — the DP7 fence's carrier, enforced by the PR 3 entry above). The PR 1 orchestrator arm claims the row and fans the stored ruleset out to every node with a live attached VM on the network. **Deliberately journaled only when the firewall field rode the request** — other NDS-field updates (cidr, DHCP, ...) bump the generation but mint no operations (they dispatch nothing), and a name-only update touches neither; an empty ruleset (`[]`) journals too (a real mutation — the dispatch leg carries the DP4 baseline, per the PR 3 entry above). **Reporting (DP6)**: the `policy_application` prose notes are **replaced** by the standard task surface — a firewall-carrying update answers with the mutation shape (`{accepted, task_id, network_id, summary, next_refresh_path}`), the summary honest about the dispatch semantics (for `[]`, naming the DP5 clear semantics — the baseline, per the PR 3 entry above); terminal failures surface their cause through the #502 task reads, and the network detail's `last_task` now resolves to `UpdateNetworkPolicy` (the detail query already keys on `resource_kind 'network'` — zero extra work, pinned). **Response-shape disclosure**: the shape is keyed on the request — non-firewall updates keep the read-after-write detail response they always returned (they journal nothing); the task shape carries `network_id` top-level and the detail shape carries it nested under `detail`, and the UI's `updateNetwork` (declared return type `{network_id: string}`, response discarded beyond cache refresh) never reads either — no consumer changes (chvctl has no `network update` verb; the contract harness has no row for the route). Also folded from review: the update transaction now opens `BEGIN IMMEDIATE` (the network_delete/operations precedent) so two concurrent updates cannot both read generation N and mint the same per-generation idempotency key, the legacy-residue case (an existing, non-tombstoned network with no `network_desired_state` row — silently no-opped by the pre-#355 UPDATE — now fails loud with a clear error instead of minting a generation-less operation), and the op-INSERT failure path routes through the #406 `map_operation_insert_error` 409 discipline (the DeleteVm/ResizeVm idiom: a key collision fails closed with a Conflict naming the recorded operation, never an opaque 500 — unreachable defense-in-depth under the serialized writer). The route's auth/ownership/tombstone gates are unchanged (operator-or-admin, `require_network_owner`, the #499 DP9 predicate). Tests (`network_policy_reporting.rs`, migrated + extended): the task-shape response with the journaled row pinned field-by-field (type, Accepted, per-generation key, owner, generation), the detail's `last_task` resolution, the clear story (apply + clear mint two per-generation tasks, the honest clear summary), the non-firewall no-journaling pin (name-only and cidr-only: detail shape, zero operations, generation still bumps), the unchanged vocabulary/rejection pins, and a concurrency pin (the quota-race suite's temp-file WAL pool shape: 8 simultaneous firewall updates → 8 distinct per-generation tasks, consecutive keys, no lock-contention failures, generation advanced exactly 8 times). Refs #355 (closed by the PR 3 entry above).
- **Agent / control plane (network firewall-policy dispatch carrier — issue #355, PR 1 of the adopted decomposition, Option A + B baseline)**: the network-policy surface's dispatch carrier, landed dead-but-live with **no producer and zero behavior change** — no route journals an `UpdateNetworkPolicy` operation until the BFF leg lands (PR 2; the #513/#522 PR 1 precedent). The finding it serves: `POST /v1/networks/update` with `firewall_rules` persists to `network_desired_state` and is **never dispatched to any node** (dead configuration with a 200), and rule updates after a topology exists never propagate (only a brand-new VM create carries the new snapshot, via the already-shipped attach-time policy join). Four additive pieces: (1) **proto** — an `ApplyNetworkPolicy` RPC on the node `LifecycleService` beside `CreateVolume`/`DeleteVolume`, request `{meta, node_id, network_id, policy_json}` (the stored `firewall_rules_json` verbatim; the NDS generation rides `meta.desired_state_version` — the DP7 fence, enforced from PR 3); (2) **node_client** — the CP-side `apply_network_policy` dispatch method with the house transport discipline (timeout, circuit breaker, operation-id metadata); (3) **orchestrator** — the `"UpdateNetworkPolicy"` dispatch arm, intercepting before single-node resolution exactly like `UpdateOverlay` (DP2: networks are fleet-wide — `networks.node_id` is NULL for the operator-created networks that carry rules — and materialization is per-node and lazy), resolving the target set as **nodes with ≥1 live attached VM on the network** (`vm_nic_desired_state` × `vm_desired_state`, tombstone-aware: a `Deleting` VM's node is excluded), fanning out with the UpdateOverlay discipline (#378 §7 all-refusals fast-fail terminal `Failed`/`UNSUPPORTED_BY_AGENT` without retry, mixed failures on the shared retry curve, #502 partial-success roll-up naming both sets); zero targets is a no-op `Succeeded` (a fleet network with rules but no attached VMs is the normal create-then-populate order — the attach-time snapshot applies the policy at first materialization), and a missing or `'Deleting'` NDS row is likewise a no-op `Succeeded` (a policy update racing a network delete has nothing to apply); (4) **agent** — the `apply_network_policy` handler: safe-id rejection at the node boundary (the network id becomes the nft table name), fail-closed parse of `policy_json` BEFORE nwd (the M4.4 N7 class — the CP is a trusted-but-buggy peer), application through a new **checked** `NwdClient::set_firewall_policy_checked` — the same nwd `SetFirewallPolicy` call the attach-time path makes, but inspecting the inner result — and the **#360 discipline unchanged by this PR**: a semantically empty ruleset is a no-op ack, never dispatched (nwd engages default-deny even for `[]`, which would cut the network's guests off entirely, including DHCP); PR 3 flips that at the policy boundary per the ruled DP4 (`[]` = no user rules → baseline DHCP/DNS/conntrack allows + default-deny). **The review-discovered swallow, fixed in-carrier and disclosed**: nwd reports SEMANTIC refusals (unknown topology `NotFound`, engine failure, vocabulary rejection) as a gRPC `Ok` wrapping an `err_result`, and the pre-existing shared `NwdClient::set_firewall_policy` maps only the transport error — so a caller using it acks a false success when the apply was refused (the #355 lie in task form). The carrier therefore uses the checked variant (the `ensure_network_topology` discipline); the unchecked method stays byte-identical for its other caller — the attach-time path, whose swallow of nwd refusals is a **pre-existing gap this PR does not change (zero-behavior-change contract), flagged for follow-up**. **The M2.2b carve-out, the one load-bearing difference from every sibling nwd-side-effect RPC: the handler is deliberately ACCEPTED in core-managed mode** — policy application already runs behind the Core authority at VM attach (the core executor's `set_firewall_policy` call), the Core store models no network state to journal into, and the CP operations row is the journal; what M2.2b refuses is the legacy fragment path's NodeCache network-axis writes and unprompted topology ensure, and this handler does neither (it applies policy to an EXISTING topology — nwd fails closed on an unknown one — and writes no cache). The CP-side gRPC lifecycle shim answers `unimplemented` naming the adopted BFF-direct journaling decision (the #513/#522 convention). Tests: agent-tier (6) pin the non-empty apply byte-identically through a recording mock nwd, the **nwd-refusal surfacing** (an `err_result` fails the operation with the code and summary riding the error — the mock proves the call reached nwd, so it cannot pass vacuously), the empty-ruleset no-op (summary-pinned so it cannot pass vacuously), the unsafe-id and malformed-JSON boundary refusals, and the **core-managed acceptance pin** (a core authority attached, the carrier still applies — the test names the carve-out, so a future copy-paste of the sibling `unimplemented` guard fails loudly); CP-tier (7) pin the fan-out to live-attached-VM nodes only (a `Deleting` VM's node excluded), the NDS-generation threading, the empty-ruleset and zero-target no-op successes, the missing/Deleting-NDS no-op successes (with a live target on the tombstoned network proving the branch is not vacuously safe), the **mixed-failure retry semantics** (one node reachable, one node's transport down → `RetryPending`, not terminal — the overlay arm's discipline pinned for the network-policy leg), the **partial-success all-refusals shape** (one node acks, one refuses → terminal `Failed`/`UNSUPPORTED_BY_AGENT` with the applied set named beside the refusing set), and the all-refusals terminal fast-fail with no re-dispatch across ticks. **Living-doc note**: the M2.2b single-writer enumeration in `docs/specs/cellhv-core-journal-executor.md` — which states every legacy nwd-side-effect handler fails closed in core-managed mode — gains a dated 2026-10-08 note naming this carrier as the one ruled exception (the design doc §3 DP3), so the spec does not lie by omission. Design writeup (adoption record, 2026-10-08: Option A + B baseline, DP4 ruled baseline+default-deny, DP1-DP3/DP5-DP7 as recommended, Option C rejected; this is PR 1 of 3): [`docs/design/issue-355-network-policy-dispatch.md`](docs/design/issue-355-network-policy-dispatch.md). Refs #355.
- **Packaging / CI (converged WebUI container package-smoke leg — issue #549, the #447 tier-label gate)**: `scripts/package/smoke-webui.sh` + `packaging/container/Dockerfile.webui-smoke` + `packaging/container/webui-smoke-entrypoint.sh` (+ `make package-smoke-webui`, wired into `package-pr.yml` after smoke-rpm) — the qualification leg that gates the controlplane-served UI's deployment tier. The leg builds a container image **from the built `.deb`s** (not build-tree artifacts, the smoke-deb/smoke-rpm tier discipline — it proves the packaging contract: `/usr/bin` binaries, `/usr/share/chv/ui`, `/usr/share/chv/migrations`, the packaged example edge) in the post-#447 converged shape: the **packaged proxy-only nginx edge** (`/usr/share/chv/examples/chv-example.conf`, installed verbatim into `sites-enabled` — the exact file operators are told to install) in front of `chv-controlplane` with **`[webui] enabled`** against the packaged tree, plus `chv-agent` behind the edge's `/ws/` console proxy. The entrypoint mirrors the systemd units' shapes without systemd (`runuser` as the `chv` service user, the units' `ExecStart` argv, `RuntimeDirectory`/`StateDirectory` equivalents): generates TLS material (quick-install's cert shapes — CA, server cert, and the agent client cert the enrollment flow would normally mint, so the agent config's cert paths resolve), writes a package-mode `controlplane.toml` (`http_bind` loopback **behind the edge** — quick-install's `0.0.0.0` no-edge judgment deliberately does not apply), seeds the bootstrap admin (bcrypt cost 12, `must_change_password=1`, the quick-install contract, sqlite3 as the service user for WAL discipline), and starts controlplane → agent → nginx. **22 assertions, all through the edge's single `:80` listener**: `/` 200 + HTML shell + `no-cache, no-store, must-revalidate`; a `/_app/immutable/` asset 200 + `public, max-age=31536000, immutable`; `/observability` hard-load serves the shell; `/v1/<missing>` is a **JSON** 404 (reserved prefix, never the SPA shell); `/metrics` unauthenticated 401 (admin-gated route not shadowed); the login round-trip; `/api/v1/auth/me` identity; **the first-login flow** (the seeded admin's `must_change_password=1` gates every BFF route with 403 `PASSWORD_CHANGE_REQUIRED`, so the leg walks `POST /v1/auth/change-password` → re-login → fresh JWT, exactly the UX every fresh deployment sees); `POST /v1/overview` 200 JSON (the BFF namespace the UI itself drives — `/v1/*` merged bare into the CP listener, distinct from the CP's own `/api/v1/*` auth surface); and the `/ws/` leg — a websocket upgrade with an invalid token must be answered **by the agent** (its bare `StatusCode::UNAUTHORIZED`, empty body — never an nginx 502/504), proving the edge's node-segment-stripping `/ws/` proxy reaches the real agent console listener. **Requests run from inside the stack container** (engine `exec` against `127.0.0.1:80`): host-side port publishing is unreliable on locked-down hosts (rootless podman without routed netns access) and the leg's contract is the edge's single listener, not the host mapping; a failed publish falls back to running unpublished rather than aborting, and the published host port remains a debugging convenience only. The driver is container-engine-agnostic (`CONTAINER_ENGINE=docker|podman`; CI uses docker) with `CONTAINER_BUILD_NETWORK` and `WEBUI_SMOKE_BASE_IMAGE` escape hatches for constrained local hosts. **Local qualification evidence, deviations disclosed**: the passing run (2026-10-08, 22/22) used locally-built packages on a glibc-2.39 host, so the base image was overridden to `ubuntu:24.04` (the CI leg builds on the `ubuntu-22.04` glibc pin and runs the `debian:12-slim` default — the exact reason that pin exists, `docs/release/PIPELINE.md`), and `--network=host` for the image build (the sandbox has no container-netns DNS); the CI run of this PR's `package-pr.yml` provides the `debian:12` leg. **Scope cuts, disclosed**: the agent runs un-enrolled (disconnected, retrying the control plane — tolerated by design; its console listener on 8444 is the `/ws/` upstream), there is no KVM and no live guest console — the `/ws/` assertion proves the edge→agent proxy contract, not a guest session (guest-level UI behavior is #355's surface); stord/nwd run only as the agent supervisor's children without the systemd units; and the image is **not published anywhere** — no CI job pushes it, it exists to run the leg. The stale pre-#447 root `Dockerfile`/`docker-compose*.yml` (nginx-statics shape, prod compose marked legacy) are deliberately untouched — reshaping them is a separate decision. **Docs**: the serving-from-packages tier moved **[CODE-SUPPORTED, UNQUALIFIED] → [CONTAINER-VERIFIED]** with dated notes at every reference site (DEPLOYMENT-ARCHITECTURE §2.2/§5 UC-3/§8 D3, DEPLOYMENT.md "Serving the Web UI in package mode" + its Notes, PACKAGING.md, the example conf's own header, and PIPELINE.md's smoke inventory). Closes #549.
- **Installer (quick install — issue #482, the one-line installer)**: `scripts/quick-install.sh` — a curl-pipe-bash path that turns a fresh Linux host into a working CHV lab in one command: the control plane with the WebUI served by the binary itself (the #447 D3 shape — `[webui]` enabled in the generated `controlplane.toml`, **no nginx involved**), the local agent enrolled against it (`chv-agent` + `chv-stord` + `chv-nwd` under the packaged systemd units), TLS material, the bootstrap token (seeded via the loopback-only `/internal/bootstrap-token` route), and the bootstrap admin user — config under `/etc/chv`, success block with the WebUI URL, admin-credential instructions, and status commands. `curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh | sudo bash -s`. **Artifact source is tagged, versioned GitHub releases only** (the publish pipeline the #508 prune maintains): latest stable is resolved via the GitHub API (`releases/latest`), a `--version` pin (or `INSTALL_CHV_VERSION`, the install.sh house name) selects a tag, and `nightly` is refused explicitly — no nightly default, no nightly pin. **Platform detection, reality-checked against the v0.3.0 release assets**: x86_64/aarch64 → amd64/arm64 asset naming; distro family picks the artifact leg — `.deb` on Debian-family (via `apt-get install ./…`, `dpkg -i` fallback), `.rpm` on RH-family (dnf/yum), release tarball fallback elsewhere — with both legs converging on the identical package layout (`/usr/share/chv/ui`, `/usr/share/chv/migrations`, packaged units) and the identical post-install flow, so one config shape serves both. **Checksums verified fail-closed**: packages against the release's `SHA256SUMS` (exact-filename matching — the release job's lifecycle-test leg sweeps stray `0.0.1` packages onto releases, so globbing would verify the wrong artifact), tarball against its `.sha256` sidecar; a missing asset, a missing checksum entry, or a mismatch aborts before anything is installed. **Disclosed judgments**: (1) `http_bind = "0.0.0.0:8080"` (install.sh uses `127.0.0.1` behind its nginx edge) — with no edge, the binary's own listener is the only front door; static assets are unauthenticated by design, every API route keeps its auth, no TLS on this path. (2) The `/ws/` serial console does not work on this path — the binary does not proxy `/ws/` (#447 decision, maintainer-ratified 2026-10-07) and no edge is installed; documented in the success block and `docs/DEPLOYMENT.md`. (3) **arm64 hosts fail closed today**: the script is arm64-ready (correct `linux-arm64` asset naming) but the release pipeline publishes linux-amd64 assets only, so an arm64 host aborts with that explanation — a pipeline gap, flagged in the PR. (4) **Idempotency**: a re-run upgrades artifacts in place and never rewrites `/etc/chv` config, certs, the database, or secrets; freshness is decided by a marker in the generated `controlplane.toml`, an unconfigured package example-conffile (placeholder `jwt_secret`, no database) is taken over loudly, and both a deployment this script did not configure (hand-managed packages, or `install.sh`'s `/opt/chv/ui` + nginx layout) and a database without configuration (a partial or hand-managed state — fresh config would mint a new `jwt_secret` against a live database) are refused unless `--force`. (5) **Uninstall**: `--uninstall` removes software and preserves `/etc/chv` + `/var/lib/chv` (mirroring `docs/install/uninstall.md`); `--uninstall --purge` also removes data and config; the service users are retained. (6) No bridge/NAT bootstrap, base-image download, or dev-resource seeding — this path stops at "enrolled node + WebUI"; the qualified `install.sh` keeps its seeding. **Reuse vs fresh, disclosed**: the shape-independent parts are mined from `scripts/install.sh` (user/group names and grants, `/etc/chv` layout and file modes, the systemd-unit-from-tarball discipline, cert generation, bootstrap-token creation and its API-then-sqlite3 seeding flow — the sqlite fallback runs as the `chv` user via `sudo -u`/`runuser` (install.sh's proven shape; a root-run sqlite3 leaves root-owned WAL sidecar files the controlplane then fails on), with the interpolated SQL guarded by a fail-closed format check on the hash (the sqlite3 CLI does not bind extra args to `?` placeholders — install.sh's fallback idiom is rejected by the CLI, a pre-existing drift flagged in the PR, not touched there), admin seeding with bcrypt cost 12, the Cloud Hypervisor pinned-digest download, the chown/storage-ownership contract) and the tarball-leg directory setup mirrors `packaging/scripts/postinstall.sh`; a shared helper library was judged worse than duplication-with-pointers because `install.sh` must stay byte-untouched (it is the qualified path) and a curl'd script cannot source repo files without a second fetch — the drift risk is bounded by the shared conventions being pinned in docs. Written fresh: everything nginx-shaped (no edge at all), the release-API asset resolution, the checksum discipline, the freshness rules, and the uninstall path. **Tier label: [CODE-SUPPORTED, UNQUALIFIED]** — no qualification leg exercises this path yet (same tier the #447 package-serving shape started at); `scripts/install.sh` remains the qualified deployment path, byte-untouched. **Validation, disclosed**: `bash -n` + `shellcheck` clean; `--dry-run` executed against the real v0.3.0 release on both legs (deb packages and tarball downloaded and checksum-verified) — including through the documented curl|bash stdin transport (`cat script | bash -s -- --dry-run --version 0.3.0`); sandbox tests cover config generation (`[webui]` enabled, binds, token paths, #385/#504 pass-through keys, modes), the freshness rules, encryption-key mint-and-preserve, and the RC→package-version mapping (`0.4.0-rc.2` → `0.4.0~rc.2`); **gap, flagged loudly**: no end-to-end container/host smoke test exists for this path (no Docker in the authoring environment; the package smoke pattern is deb/rpm-shape and does not run the quick path) — the first qualification leg must run the script on a fresh host and assert enrollment + WebUI serving. Docs: `docs/DEPLOYMENT.md` gains the "Quick Install (single command, from GitHub releases)" section beside the qualified path with the tier label and these disclosures. Closes #482 (the issue's one-line ask — a one-line installer like the o3k shape: curl|bash, platform detection, systemd setup — is met; the o3k reference was aspirational shape only). (#482)
- **Control plane (Web UI served from the binary — issue #447, decision D3 target, `docs/DEPLOYMENT-ARCHITECTURE.md` §8 D3)**: `chv-controlplane` can now serve the built UI tree itself, from its existing HTTP listener — the phased D3 resolution's target leg. Concretely: (1) **`[webui]` config section** (`chv-config`, `ControlPlaneConfig`) — `enabled` (default `false`, fail-closed: no static serving surface appears unless the operator opts in) and `dir` (default `/usr/share/chv/ui`, matching the nfpm content entry; `scripts/install.sh` writes `/opt/chv/ui` and enables the section for its own tree); the packaged `controlplane.toml` (`docs/examples/controlplane.toml`) documents the section, disabled. (2) **Prefix-guarded static fallback** in `admin_router` (`crates/chv-controlplane-service/src/api/router.rs`): with the section enabled, the JSON-404 fallback is replaced — for non-reserved paths only — by `tower-http` `ServeDir` from disk (the workspace pin gains the `fs` feature; rust-embed was ruled out by the issue because `ui/build/` is gitignored). Reserved prefixes keep the JSON `NOT_IMPLEMENTED` 404 byte-exactly: `/v1`, `/api`, `/admin`, `/health*` (glob on the first segment), `/ready`, `/internal`, `/metrics` — an API miss stays machine-readable, never the SPA shell. (3) **SPA fallback** mirroring `install_nginx`'s `try_files $uri $uri/ /index.html`: a 404 from ServeDir serves `index.html`. (4) **Cache headers** mirroring install.sh: `index.html` (direct, the `/` directory index, and the SPA fallback) is served `no-cache, no-store, must-revalidate`; `/_app/immutable/` is served `public, max-age=31536000, immutable`; other assets carry no `Cache-Control` (nginx parity, including the try_files internal-redirect semantics where the SPA fallback gets index.html's no-cache). (5) **Convergence**: `install_nginx` and `packaging/nginx/chv-example.conf` shrunk to proxy-only edges (everything to the binary, `/ws/` console proxy kept at the edge), bounding the acknowledged drift between the two copies; install.sh's UI tree is now owned by the `chv` user (the binary reads it, not nginx; files stay world-readable). **Middleware posture, verified and pinned**: the fallback sits OUTSIDE the BFF/admin auth layers (the shell must load before login — static assets are unauthenticated, exactly what the issue specifies) and outside the CSRF middleware, which is a non-GET content-type gate on matched API routes only (GETs pass regardless, #496 untouched); the router-level `security_headers` layer wraps the fallback, so served assets carry the CSP/nosniff/DENY/referrer-policy set; matched routes always win over the fallback (`/health` still answers JSON with the UI enabled). A non-GET/HEAD request to a static path gets ServeDir's 405 (nginx parity for POST-to-static; disclosed — the issue specifies GET serving only). Startup logs name the served dir, and `enabled = true` with a missing dir warns loudly and 404s every UI route (fail-closed, no crash — a startup abort was not specced and is left as the operator's warn-driven remedy). **The `/ws/` serial-console proxy decision (the issue's explicit either/or), resolved as DOCUMENT, not implement — RATIFIED by the maintainer, 2026-10-07**: the binary does not proxy `/ws/` — the serial console still requires an edge proxying `/ws/` to the agent on `127.0.0.1:8444`, documented in `docs/DEPLOYMENT.md`, both converged nginx confs (which retain the `/ws/` location), and `docs/OPERATIONS.md`'s console-disconnected row. Implementing a console proxy in the binary (~150–250 LOC) would have required design decisions the issue did not rule on (auth posture for proxied websocket upgrades, token validation at the CP tier, node routing); the maintainer ratified the documented option, closing the issue's decide-before-implementation criterion. **Review ruling 2, folded (2026-10-07): the UI's `/metrics` route is renamed to `/observability`** — the former top-level `/metrics` page (an Overview alias, `ui/src/routes/metrics`, itself a client-side redirect to `/`) was shadowed by the control plane's matched admin prometheus route on every hard load: F5/deep-link returned 401 or prometheus text and the SPA redirect never ran. The SvelteKit route now lives at `ui/src/routes/observability` (single lowercase segment, matching the app's route vocabulary; not a reserved prefix), with the app-shell alias, the page's own `getPageDefinition` call, and both UI test files updated; the prometheus endpoint is untouched. **Behavior change, disclosed**: pre-existing `/metrics` UI bookmarks break — they were already broken by the shadow (they never reached the page); the rename makes the breakage honest and the page reachable again at `/observability` (which redirects to Overview, as `/metrics` always did in-SPA). A new service-tier pin is the fix's proof: `/metrics` keeps the admin-gated prometheus route (401 unauthenticated; the handler with a token) while `/observability` serves the SPA shell. **Tier labels unchanged**: serving-from-packages stays [CODE-SUPPORTED, UNQUALIFIED] until the container package-smoke leg (start the binary with `[webui] enabled = true`, assert the UI is served) — the §2.2/§5 UC-3/§8 D3 rows carry dated #447 notes instead. Tests: `chv-config` pins the section (absent → disabled + default dir; present → overrides; a non-path `dir` value is a parse error); the service suite pins the route with a fixture tree (real bytes: `/` and the SPA fallback serve the shell with no-cache, the immutable asset serves its bytes with the 1-year header, plain assets get no Cache-Control), the reserved-prefix JSON 404s (all seven spellings), the disabled default (JSON 404 everywhere), security headers on a served asset, `/v1` 401 and the legacy-route 415 `CSRF_REJECTED` with the UI enabled (forbidden outcomes unchanged), matched-routes-still-win, the missing-dir 404, the non-GET 405, and the /metrics-vs-/observability split; the UI suite (`svelte-check`, vitest 290, `vite build`) passes with the rename. `admin_router`'s signature gains the `WebUiConfig` parameter (all call sites updated; the chvctl contract harness passes the disabled default). Closes #447 — every scope item landed, the `/ws/` decision ratified (2026-10-07), and the review's READY AFTER FIXES findings folded; the container package-smoke leg remains open on the issue as its own qualification gate. (#447)
- **chvctl (`vm import` — issue #532, the route's first in-tree client)**: `chvctl vm import <name> --file <path>` — the CLI surface for `POST /v1/vms/import`, which the #531 CSRF multipart gate made reachable end-to-end but which nothing in the tree called (no UI import flow targets it and no chvctl verb existed — the issue's completeness finding). The argument shape mirrors `image import` (positional name + a long flag for the source); the output mirrors it too ("VM import initiated." plus the response). The wire contract is the route's whole request: a multipart form with a `name` text field and a `file` binary part (the server validates the qcow2 magic on the uploaded bytes; a non-qcow2 file is a loud 400 naming it), the response carries the server-minted `id`, the round-tripped `name`, a `Pending` desired state, and the node-side `disk_path` — no `task_id` — and the journaled VM, `-disk` volume, and `CreateVm` operation are stamped with the importing operator (#386/#481). **The CSRF discovery, disclosed**: chvctl's client had NO CSRF mechanism before this — every existing mutation is JSON, and `application/json` is itself the gate's admissible un-forgeable shape, so no header was ever needed; the UI's `bffFetch` (also always-JSON) sends no such header either, and the tree has no CSRF token issuance or verification anywhere (the `x-csrf-token` name appears only in the BFF's CORS allow-list — #531's gate is presence-based by design and never reads the value). The new `BffClient::post_multipart` method — chvctl's first and only multipart request — therefore wires the marker minimally within the client tier: a fixed non-empty `x-csrf-token` constant, not a secret; if a token model is ever introduced, that is the single send-site to adopt it. No BFF/UI/store change. The contract harness goes 46 → 49 rows, still zero pinned-broken: a green import end-to-end (the multipart request shape — the `name`/`file` part names pinned by the journaled `display_name` rows and the byte-identical written disk, the NON-EMPTY `x-csrf-token` header captured by a harness middleware on the command's own wire path, the #386/#481 ownership stamping, the Accepted `CreateVm` operation keyed `import-vm-{vm_id}`, and the response shape pinned through a re-drive of the command's own client method), the CSRF-gate rejection row (the same multipart request without the header — and with a blank one — is 403 `CSRF_REJECTED` with zero journaling, sent with a fully valid operator JWT so the rejection is provably the CSRF layer and not auth — the exact misattribution risk the issue named), and the non-qcow2 400 (the file part's content contract, surfaced through the command's error path, zero journaling). The harness's `AppState` also gained a temp `agent_runtime_dir` (the import handler writes the uploaded image there; the JSON routes never touch it — the `csrf_multipart_import.rs` pattern; previously a hardcoded `/var/lib/chv/agent` no CI runner guarantees). **Review-folded client-side upload guard**: the as-first-committed `read_import_file` was an unbounded `std::fs::read` — a near-cap file (the server allows 100 GiB) would buffer entirely into heap, and a device or FIFO path would read until OOM; the fold adds a regular-file check and a size guard mirroring the server's 100 GiB cap (two unit tests pin both refusals), a same-JWT-succeeds-on-a-JSON-route assertion in the CSRF-rejection row (the gate runs before auth, so the 403 alone could not distinguish a CSRF rejection from an auth failure), and a CORS-invariant cross-reference in the `post_multipart` doc comment. The cli-spec documents the command, its multipart+CSRF client-tier contract, and the response/ownership flow. Closes #532: the route now has its first in-tree client. (#532)
- **WebUI (volume `Delete` — issue #522, PR 4 of the adopted decomposition, DP12, the final PR)**: the volume detail page's danger Delete button — until now the page offered Attach/Detach/Resize only, and no UI affordance could delete a volume (the #522 filing). A `danger`-variant Delete button beside Attach/Detach/Resize (`ui/src/routes/volumes/[id]/+page.svelte`) opens the page's existing in-place `confirmingAction` Confirm/Cancel group (never `window.confirm` — the images page's `confirm()` is the counter-precedent explicitly not followed) with DP12's copy naming the volume, its size, and the irreversibility ("the backing store on the node is destroyed; this cannot be undone" — built by `buildDeleteConfirmText`, `$lib/webui/volume-delete.ts`, the volume-create.ts helper-tier mirror). Confirm posts the route's whole body — `{"volume_id"}` via the new `deleteVolume` BFF client helper (`POST /v1/volumes/delete`, #535) with the payload builder emitting exactly the one contract key (a `force` flag and a `--kind` override are structurally inexpressible, DP5/DP6) — through `mutateWithRefresh()` with the VM-delete sibling's options (`volumes:` cache pattern, `detailId`, the 2 s delayed re-refresh so the tombstone lands), then navigates to the volumes list: the volume's rows persist (DP1) but the operator's next surface after accepting a delete is the list. **Disabled when attached — the DP5 mirror made visible**: the button is disabled while `attached_vm_id` is set, with a tooltip naming the detach-first path ("Volume is attached — detach it before deleting"), mirroring how the page's own Attach/Detach buttons disable on their inapplicable states. The accept-time guards remain the server's story — and the delete mutation deliberately passes no generic `errorMessage` to `mutateWithRefresh`, so a refused delete renders the route's own loud guard text in the toast verbatim (the detach-first 400, the in-flight 409 naming the operation) rather than a generic "Delete failed" — the one divergence from the page's other mutations, whose generic strings would mask it (review-folded: the as-first-committed version passed `'Delete failed'`, whose generic string took precedence over the BFF message). **No list-row delete**, by DP12's letter — a destructive verb on a table row is one mis-click from data loss; the images page's list-row delete is the counter-precedent explicitly not followed. **The tombstone render, one drift fixed**: #535's changelog claimed the read surfaces render `'Deleting'` "with zero UI work" — true of the data tier (the list/detail queries COALESCE `desired_status` first, and the detail header displays it), but the volumes **list table rendered no status column at all** (columns were identity/attachment/placement/health/size/last-task), so a tombstoned volume was invisible on the list — the exact surface the post-delete navigation lands on. This PR adds the list's `State` column (the VM list's badge-column convention, `StatusBadge` + a tone mapper mirroring the detail page's vocabulary) and adds `'deleting'` to the detail page's failed-tone vocabulary (it previously fell to `unknown`) — so a deleting volume now renders "Deleting" on both surfaces. **Task surfacing — verified, zero new work**: the accepted `DeleteVolume` operation lands in the detail page's existing Recent Activity `TaskTimeline`, which renders #530's journaled terminal-failure cause (`error_code`/`error_message` pass through the `volumes/get` recent-tasks read verbatim) — a failed dispatch (e.g. LVM `lvremove` refused on an LV with snapshots, or the core-managed fail-closed refusal) shows its cause there with no changes. New vitest coverage (`ui/src/lib/webui/volume-delete.test.ts`, the volume-create.test.ts mirror) pins the helper tier: the payload builder's exact one-key contract (force/kind asserted absent) and the confirm copy's volume/size/irreversibility clauses — the confirm gate, disabled-when-attached state, and post-delete navigation are page-component behavior the repo's vitest tier does not render (route pages have no component tests; only leaf components do), argued as not pinnable without inventing a new test pattern. Validation: `npm run check`, `npm run test`, `npm run build` under `ui/`. Non-scope: #533 (attach-locator), any BFF behavior, list-row delete (explicitly never), a `--watch` flow. Rollback: revert removes the UI surface; the route and CLI remain, the API is unchanged. Design writeup (§5.1 DP12): [`docs/design/issue-522-volume-delete-api.md`](docs/design/issue-522-volume-delete-api.md). (#522)
- **chvctl (`volume delete` — issue #522, PR 3 of the adopted decomposition, DP11)**: the CLI surface for the volume-delete route PR 2 landed (`POST /v1/volumes/delete`, #535) — `chvctl volume delete <volume_id>`, operator tier, the positional-id shape of `vm delete`/`network delete`/`image delete`. The wire contract is the route's whole body: `{"volume_id"}` (the DP11 shape). The output mirrors `volume create`'s accept-time shape and `vm delete`'s message: a one-line confirmation plus the task-carrying response (`{accepted, task_id, volume_id, summary, next_refresh_path}`), whose `task_id` feeds `chvctl task watch` — which prints the journaled terminal-failure cause (#530) if the `DeleteVolume` dispatch fails (e.g. an LVM `lvremove` refused on an LV with snapshots, or the core-managed fail-closed refusal). Deliberately **no `--force` flag** (DP5: the attached guard is the operator's safety net — force-on-delete is data-loss-plus-live-disk in one key; the BFF never sends `DeleteVmRequest.force` either) and **no `--kind` override** (DP6: the `'data'`-only kind gate is also the locator gate — an override would tombstone a row and reclaim nothing). Every guard rejection surfaces through the CLI's existing error path with the BFF's loud message verbatim (attached → the 400 naming the mutate-detach path; non-data kind → the 400 naming the VM lifecycle; in-flight op → the 409 naming the operation; enabled backup schedule → the 400 naming the schedule). The contract harness gains the design's three DP11 rows — `volume_delete_row` (green: the command's `{"volume_id"}` body against the route end-to-end, the journaled tombstone — `volume_desired_state` flipped to `'Deleting'` with the generation bump and the requester stamped as `updated_by` — the retained `volumes` row (DP1), the Accepted `DeleteVolume` operation keyed `delete-volume-{volume_id}`, the five-key response shape pinned through the #406 idempotent re-post, and the failed-task story: the accepted task flipped to a terminal failure with a recorded cause surfaces that cause through `task watch` with the unchanged non-zero exit), `volume_delete_attached_rejection_row` (the attached 400 whose loud detach-first message the CLI surfaces verbatim, zero journaling), and `volume_delete_in_flight_rejection_row` (the in-flight 409 naming the operation id, zero journaling) — taking the suite 43 → 46 rows, all green, zero pinned-broken (the #372 terminal state preserved; an unpinned destructive command is the exact failure mode that campaign existed to kill). The cli-spec's Volumes section flips its delete gap in the same PR (the #372 lesson: the spec is a third voice that drifts): `volume delete` is documented truthfully (the destructiveness, the guard 400/409s, the no-`--force`/no-`--kind` letter, the `task_id`→`task watch` flow), the `volume show` not-implemented clause stays, and the old "created volumes are retained indefinitely" note is replaced with the truthful residue disclosure (no pre-`volume create` volume is deletable — every earlier volume is embedded lineage with a NULL `volume_kind`, design §8). Drift between the DP11 sketch and #527's create, flagged not adapted: `volume create` has no built-in watch flow (it prints the task-carrying response and the operator feeds `task watch`), so `volume delete` mirrors that exact ergonomics rather than inventing a new one. The UI detail-page Delete button follows in PR 4 of the decomposition. Design writeup (§5.1 DP11): [`docs/design/issue-522-volume-delete-api.md`](docs/design/issue-522-volume-delete-api.md). (#522)
- **BFF (`POST /v1/volumes/delete` — issue #522, PR 2 of the adopted decomposition)**: the volume-delete route — the first producer of the PR 1 `DeleteVolume` dispatch carrier (#534), the platform's **first data-destroying operator surface** (high-risk disclosure, CONTRIBUTING: after the first accepted delete, operator-visible `lvs`/directory output on the node SHRINKS — real LVs and files are destroyed, irreversibly, by design; the design doc §7 carries the same disclosure). Operator-or-admin tier, beside the sibling volume routes; body `{"volume_id"}` (the design's DP11 shape — the same verb-POST convention as `vms/delete`); response mirrors the create route: `{accepted, task_id, volume_id, summary, next_refresh_path}`. **Journaling is BFF-direct, mirroring `POST /v1/vms/delete` (DP1)**: one `BEGIN IMMEDIATE` transaction writing the TOMBSTONE — `UPDATE volume_desired_state SET desired_status = 'Deleting', desired_generation + 1, updated_by` — plus an `Accepted` `DeleteVolume` operation (idempotency key `delete-volume-{volume_id}`, resource_kind `'volume'`, owner stamped, the bumped generation) that the PR 1 orchestrator arm claims and dispatches as the agent's close→destroy→evict. **The `volumes` row is never deleted** — the orchestrator's claim-time class resolution, clone replay's "volume rows are never deleted" assumption, and the task surfaces' living-row joins all depend on it; the read surfaces render the tombstone as "Deleting" through the existing COALESCE with zero UI work. Guard order, every rejection journaling zero rows: DP10 core-managed rejection BEFORE the transaction (the create route's #378 mirror, failing open on unreported/legacy nodes); then inside the tx — ownership (`require_volume_owner`, the #386/#481 gate), the #406 idempotent replay (a retried delete replays the recorded outcome BEFORE the guards, so the delete's own in-flight operation cannot 409 the retry), **DP6** the kind gate (`volume_kind = 'data'` only; NULL-kind boot disks/VM-embedded volumes → loud 400 naming the VM lifecycle — the gate is also the locator gate, since the carrier locator would miss an embedded disk's vm-dir-nested path and a delete would tombstone-and-reclaim-nothing; consequently NO pre-#513 volume is deletable, the legacy-residue sweep stays open), **DP5** the attached guard (non-NULL `attached_vm_id` → 400 naming the mutate-detach path, no force flag; with the design's refinement that an attachment to a VM whose own `desired_status` is `'Deleting'` does NOT count — the `networks.rs` liveness predicate — or volumes of deleted VMs would be permanently undeletable, since VM delete never clears volume VDS `attached_vm_id`), and **DP7** the reference guards (an in-flight `Accepted`/`Running`/`RetryPending` operation → 409 (the review-folded `RetryPending` leg: a create sitting in dispatch backoff must block the delete too — its retry would otherwise re-dispatch and open-with-size a fresh backing file on the now-`'Deleting'` volume, leaking storage the delete's destroy already reclaimed); an enabled `backup_schedules` row naming the volume → 400 naming the schedule and its disable path — a disabled schedule does not block; what happens to schedules on deleted volumes long-term is a disclosed follow-up). **DP9 quota release**: the canonical `storage_usage_bytes` query (#525/#526) gains one LEFT-JOIN-safe predicate — `(vd.desired_status IS NULL OR vd.desired_status != 'Deleting')`, the `networks.rs` discipline byte-exactly — so a tombstoned volume's capacity stops counting the moment the delete is journaled, releasing the owner's AND the attacher's accrual at once (enforcement and both usage meters read the same helper; no other counting rule changed — this is the one place the volume tombstone deliberately differs from the VM tombstone, whose counts keep accruing). **DP8's sibling-verb guard** lands with the route: mutate/snapshot/restore-snapshot/delete-snapshot/clone now refuse a `'Deleting'` volume (409, one predicate) — without it, an attach raced against a delete would create-on-open a fresh default-size file behind the tombstone (the #533 stray-file failure class, manufactured by this design's own window). **Review-folded tombstone backstop (review S1)**: the BFF sibling-verb guard is a non-transactional pre-check and the CP's mutation journaling had no `'Deleting'` gate — a concurrent attach whose CP-side journal landed after the delete's commit could still overwrite the tombstone (the CP mints wall-clock-millisecond generations, so the UPSERTs' generation guard never blocked a late mutation against the tombstone's small integer). The three mutation-verb patch UPSERTs in `chv-controlplane-store` (`set_volume_attachment` covering attach AND detach, `set_volume_resize`, `set_volume_snapshot`) now refuse to journal over `desired_status = 'Deleting'` at the SQL level — one `IS NOT 'Deleting'` term on each conflict arm — mapping the block to a loud `StoreError::Conflict` (gRPC ALREADY_EXISTS / HTTP 409 through the BFF's `map_ack`, the #384 precedent) instead of a misreported stale generation; the agent-fragment reconcile path (`upsert_volume`) needs no guard, disclosed: the tombstone writes `max generation + 1` and the delete's agent handler evicts the volume from its cache, so any fragment still in flight carries a generation the existing `<=` guard already refuses. Pinned by five new store-tier tests (per-verb tombstone refusal + tombstone-survives-byte-for-byte, the live-volume control, the stale-generation-still-stale disambiguation pin). A terminally-failed create does NOT block a delete (no state-machine gating beyond the guards — a broken create is exactly the volume operators most need to delete). Cache invalidation (`volumes:`/`overview`) at accept, like the create route. New BFF-tier tests: `volume_delete_route.rs` (15 rows — the happy-path row shapes including the retained `volumes` row and the "Deleting" render, each guard's rejection with zero journaling via the three-table loop, the deleting-VM refinement pin, the terminally-failed-create pin, the idempotent replay, the task-watch surfacing, the sibling-verb refusals) and the DP9 pins in `volume_quota_standalone.rs` (usage drops for owner AND attacher on all three read paths — enforcement, both meters, quota-check — plus the orphan-row LEFT-JOIN safety). chvctl and the UI detail-page Delete button follow in PR 3/4 of the decomposition. Design writeup (§5.1 adoption record, 2026-10-06, all 12 DPs as recommended; this is PR 2, must-follow-PR-1 satisfied at #534): [`docs/design/issue-522-volume-delete-api.md`](docs/design/issue-522-volume-delete-api.md). (#522)
- **Storage / agent / control plane (volume-delete carrier — issue #522, PR 1 of the adopted decomposition)**: the volume-delete surface's reclaim carrier, landed dead-but-live with **no producer and zero behavior change** — no route, CLI, or UI journals a `DeleteVolume` operation until the BFF tombstone route lands (PR 2), so nothing outside the carrier's own seams can reach it (the #513 PR 1 precedent). This is the platform's **first data-destroying primitive** (the #522 design's load-bearing finding: nothing in the tree ever reclaimed a backing store — VM delete stops at detach+close, and the hypervisor layer explicitly disclaims disk images), and it ships as two merged layers per the adopted design's one-atomic-unit argument: (1) **the stord primitive (DP3)** — a `DestroyVolume` rpc on stord's `StorageService` plus a `StorageBackend::destroy` trait method with per-backend semantics: local unlinks the backing file if present (**idempotent by contract: an already-gone backing store is a success, never an error** — PR 2's crash-redrive/operator-retry story depends on a replayed delete re-acking; documented in the rpc's proto comment); LVM runs `lvremove -y` if the LV exists (command shaping mirrors `delete_snapshot`), absent = Ok; iscsi/ceph refuse loudly with `InvalidArgument` (those classes are unqualified even at open, #379 §8 — a silent no-op would tombstone the row and reclaim nothing, the exact silent-leak failure class this exists to kill). The stord handler refuses while any open session exists for the volume (the agent is the cooperative close-then-destroy caller; stord is the defense for every other caller) and runs the same class-conditional allowlist checks `open_volume` runs — a removal path deserves the write path's hardening; (2) **the node carrier (DP2)** — a `DeleteVolume` rpc on the node `LifecycleService` beside `CreateVolume` (`{meta, node_id, volume_id, backend_class}`, the class riding the dispatch so the agent can shape the locator; NULL class emits the empty string, never a materialized `"local"`), the CP's `node_client::delete_volume` method, the orchestrator's `"DeleteVolume"` dispatch arm (class resolved in the existing claim query like the attach arm's; deliberately NOT joining the placement-schedulability set — a delete reclaims, it does not place), and the agent handler: **close → destroy → evict** — the cached stord handle is closed first, the destroy carries the **DP4 CARRIER locator byte-identical to the create handler's** (the relative `{volume_id}.img` for local, the `/dev/mapper/{vg}-{vid}` dm-path token for LVM — never the attach path's stray bare-id file, which is #533's to fix and is pinned to survive by test), the cache entry is evicted and persisted, safe-id rejection runs at the node boundary (a traversal on a REMOVAL path is worse than on a create), and the handler **fails closed with `unimplemented` in core-managed mode** (DP10, the #378/#495 single-writer posture — the orchestrator's Unimplemented fast-fail takes the refused operation terminal without retry). As-landed adaptations, flagged in the design doc's §5.1: the trait method takes the carrier locator (not a handle — the local path is resolved inside the backend, and a destroyed volume has no handle), and the node request carries the class field the draft's `{meta, node_id, volume_id}` sketch omitted. Tests mirror the #513 carrier tier: stord-backends (local remove+idempotency+the #533 stray-file pin, LVM absent-case+unsafe-id+wrong-class plus a root-gated live-`lvremove` leg in `lvm_real.rs`, iscsi/ceph loud refusals), stord-core (the handler's session refusal, allowlist refusal, idempotent happy path), agent (the close→destroy→evict ordering via a mock-stord event log, the cached/uncached variants, the DP4 locator pins for both classes, unsafe-id rejection, core-managed set membership), CP (the dispatch arm's class threading and volume/node resolution, the `Unimplemented` terminal fast-fail). The CP-side gRPC lifecycle shim answers `unimplemented` naming the adopted BFF-direct journaling decision (the #513 convention). Design writeup (§5.1 adoption record, 2026-10-06, all 12 DPs as recommended, 4-PR mirror; this is PR 1, carrying both reclaim layers): [`docs/design/issue-522-volume-delete-api.md`](docs/design/issue-522-volume-delete-api.md). (#522)
- **BFF / WebUI / chvctl (terminal-failure cause surfacing — issue #502, Option 1, maintainer-adopted 2026-10-06)**: the diagnostic the fast-fail work journals on terminal failure is now operator-visible instead of DB-and-log-only. The control plane has recorded `error_code` (`UNSUPPORTED_BY_AGENT`, `DISPATCH_FAILED`, `AGENT_REJECTED`, `MIGRATION_FAILED`, …) plus the agents' verbatim refusal text in `error_message` on terminal `Failed` rows since #498/#500 — but no BFF endpoint surfaced those columns, so an operator watching a failed `UpdateOverlay` (or any failed op) saw a bare `Failed` in every surface they actually use and needed DB access or a log grep for the cause. **BFF**: every operation-carrying response gains the two keys, passed through verbatim from the `operations` row — `POST /v1/tasks` (list items), `POST /v1/tasks/get` (the detail `chvctl task watch` polls), `GET /v1/tasks/stream` (SSE items), the per-resource recent-task listings on `volumes/get`, `nodes/get`, and `vms/get`, and `POST /v1/overview`'s `recent_tasks` panel. Additive only — no existing key changed; the fields are NULL until a failure records them and are never fabricated or defaulted (a terminal op with no recorded cause shows NULL, not `"UNKNOWN"`; the migrations read routes already serve the `migrations` table's own `error_message` and are unchanged). One deliberate pass-through, disclosed: the writers populate these fields on failure paths, not only terminal ones — a `RetryPending` row carries the dispatch failure that triggered the retry in `error_message` (the reviewers verified no consumer keys terminality off field presence), and a successful terminal write clears both fields, so stale mid-retry text never survives a success. **WebUI**: a failed operation's code renders as a chip in the failed status vocabulary (`StatusBadge`, `failed` tone) and the refusal text renders verbatim beneath it — in the shared `TaskTimeline` component (the VM/node/volume detail task panels and the overview dashboard's recent-tasks panel, which all render through it) and in the tasks page's "Failed Operations" rail; the read is one helper (`ui/src/lib/webui/task-failure.ts`, `getTaskFailureCause`) whose discipline mirrors the BFF pass-through (absent stays absent, blank counts as absent). **chvctl**: `task watch` prints the cause before its non-zero exit on a terminally-failed task (`Cause: <error_code> — <refusal text>`) — the #372 DP6 exit semantics are unchanged, the cause line is context, not a softened exit. Tests: new BFF route tests (`crates/chv-webui-bff/tests/tasks_terminal_cause.rs`) pin every extended arm — a failed op with a recorded cause surfaces code+message verbatim, a succeeded/running op surfaces neither, and a cause-less terminal op surfaces NULL (never a placeholder); a vitest tier for the UI helper (`task-failure.test.ts`, the volume-create.ts mirror); the contract harness's `task list` row pins the new keys in the list items and a new `task_watch_failure_cause_row` (42 → 43 rows, all green, zero pinned-broken) pins the get-detail shape, the cause formatter the command prints through, and the unchanged non-zero exit. Non-scope, tracked in #502: the partial-success roll-up gap (applied-nodes unrecorded on an all-refusals overlay fan-out); metrics/dashboards/alerts over the codes; #384. (#502)
- **WebUI (`Allocate Block` — issue #513, PR 4 of the adopted decomposition, DP10, the final PR)**: the volumes page's dead "Allocate Block" button is wired — it had no click handler since the page shipped, a standing lie on a shipped page. It now opens a create modal (mirroring the sibling create forms — `CreateNetworkModal`/`CreateVMModal`'s structure, per-field blur validation, accepted-task handling via `mutateWithRefresh()` with the `volumes:` cache pattern, so the list refreshes immediately and again when the `CreateVolume` task goes terminal through the existing task-stream wake path — no task-stream or cache changes were needed, `CreateVolume → 'volumes:'` was already mapped). The form posts the DP3 contract exactly: `name` (validated against the server's shared display-name guard `^[A-Za-z0-9 ._-]{1,64}$`), a **required** node select (populated from `listNodes` like the migrate modal, with a manual-entry fallback when the BFF returns no nodes — node *existence* is never gated client-side, the fail-open discipline: the server accepts and the task surfaces a bad placement, same story as chvctl's `--node`), a GiB-denominated size converted to `capacity_bytes` with the client-side bound mirroring the server's 1 ..= 64 TiB (a local mirror of `chv_hypervisor_api::resources::MAX_VOLUME_BYTES` — the UI cannot import the Rust const, so the cross-reference lives in a comment and a pinning test, the chvctl `vm.rs` precedent), and an optional storage-class select over the one shared vocabulary `{local, iscsi, ceph, lvm}` (also a commented mirror of `BACKEND_CLASSES` — the UI has no shared vocabulary source today; blank = node default, sent only when non-blank). The reserved keys `attached_vm_id`/`seed_image_ref` are not expressible from the form — the payload builder emits exactly the four contract keys. The button is hidden for viewers (operator-or-admin tier, matching the quotas page's role gating via `getStoredRole()`). **Fixed in the same PR — the phantom "Storage Driver" column (§2.2 display drift)**: the volumes list rendered `item.backend` with a hard-coded `'LOCAL_LVM'` fallback, but the BFF's volume list **serves neither `backend` nor `storage_class`** (`handlers/volumes.rs` list arm; only the detail row surfaces the class) — every row displayed the same fabricated driver. Disposition, honestly: **the column is removed, not repointed** — DP10's assumed fix (add `storage_class` to the list response) is a BFF change, and this PR is UI-only by decomposition; the column cannot show real data against the current list shape, so deleting it (and the phantom `backend` field from `VolumeListItem`) stops the mislabeling now. **Flagged need, not implemented**: a one-SELECT-column BFF follow-up adding `storage_class` to the list response would let a real column return (rendering blank as `local`); that is a maintainer scope decision. New vitest coverage (`ui/src/lib/webui/volume-create.test.ts`) pins the helpers the modal uses: the 64-TiB mirror byte-for-byte, the GiB→bytes conversion, the display-name/vocabulary/bounds validation edges (including the cleared-number-input and case-variant/alias rejections), and the payload builder's exact key set (the reserved keys asserted absent) — the sibling create modals have no component tests, so the coverage lands at the helper tier the repo's harness (vitest, no Svelte component rendering for these forms) supports. Validation: `npm run check`, `npm run test`, `npm run build` under `ui/`. Non-scope: #522 delete, DP4 attach-at-create, `seed_image_ref`, chvctl (landed #527). Design writeup (§5.1 DP10): [`docs/design/issue-513-volume-create-api.md`](docs/design/issue-513-volume-create-api.md). (#513)
- **chvctl (`volume create` — issue #513, PR 3 of the adopted decomposition, DP9)**: the CLI surface for the standalone volume-create route PR 2 landed (`POST /v1/volumes/create`, #524) — `chvctl volume create <name> --node <node_id> --size <bytes|K|M|G|T> [--storage-class <local|iscsi|ceph|lvm>]`, operator tier. `--node` is clap-required (standalone volumes have no VM to place them and the route has no default placement node — DP3; a bogus node id is the server's Accepted-then-Failed-task story surfaced by `task watch`, so the client does no node-existence pre-check). `--size` is **bytes-denominated**, deliberately unlike `vm create`'s GiB-valued `--disk-size-gb`: the route's contract field is `capacity_bytes`, so the flag goes through the existing `parse_size_bytes` (a bare number is bytes, `K`/`M`/`G`/`T` suffixes are binary) with the unit spelled out in the help text, and the 1-byte ..= 64-TiB bound is mirrored client-side from the single shared constant (see the Changed consolidation entry) so an oversized or zero size fails locally with the same rule the server enforces. `--storage-class` follows the #519 discipline exactly as `vm create`'s flag does: trim before validating and before sending, client-side vocabulary validation against the one shared `BACKEND_CLASSES` list (no server round-trip for a typo), server-side node-capability check authoritative. Neither reserved key is expressible from the CLI — `attached_vm_id` (attach is the mutate path's job, DP4) and `seed_image_ref` have no flags; the BFF's loud 400s are the API-user story. The response's `task_id` feeds `chvctl task watch`; the `volume_id` is server-minted. The contract harness gains the design's three DP9 rows — `volume_create_row` (green: route, field names, and the journaled row shapes asserted directly, this create being BFF-direct journaling rather than a mutation-service forward — owner stamped with `claims.sub`, the bytes-denominated capacity, the trimmed class, `volume_kind 'data'`, the standalone `Pending` desired state with NULL `attached_vm_id`, and the Accepted `CreateVolume` operation keyed `create-volume-{volume_id}`), `volume_create_storage_class_rejection_row` (a valid-vocabulary class the node does not offer → 400 with zero journaled rows across `volumes`/`volume_desired_state`/`operations`), and `volume_create_requires_node_row` (a blank `--node` value → the server's trim-and-reject 400, pinning the server-side half of the flag's clap-required-ness) — taking the suite 39 → 42 rows, all green, zero pinned-broken (the #372 terminal state preserved; an unpinned new command is the exact failure mode that campaign existed to kill). The cli-spec's Volumes section flips its create gas in the same PR (the #372 lesson: the spec is a third voice that drifts): `volume create` is documented truthfully (args, flags, the bytes-denominated `--size`, the reserved-key 400s), while `show`/`delete` stay "not implemented" (delete is #522). Design writeup (§5.1 DP9): [`docs/design/issue-513-volume-create-api.md`](docs/design/issue-513-volume-create-api.md). (#513)
- **BFF (`POST /v1/volumes/create` — issue #513, PR 2 of the adopted decomposition)**: the standalone volume-create route — the first production producer of the PR 1 `CreateVolume` dispatch carrier (#523), and the first volume-create surface of any kind: until now every volume in existence was born inside `POST /v1/vms`'s transaction. Operator-or-admin tier, beside the sibling volume mutation routes. The payload follows the #372 DP8-frozen contract plus this design's additions: `name`/`display_name` (validated by the shared display-name guard), **required** `node_id` (no first-enrolled-node default — silent placement of storage is worse than silent placement of a VM), positive `capacity_bytes` ≤ 64 TiB (the `MAX_VOLUME_SIZE_GB` discipline), optional `storage_class` (validated against the single shared vocabulary in `chv-hypervisor-api`; absent/blank journals NULL = local, never materialized — the → `backend_class` translation stays at the orchestrator/node_client seam), `volume_kind` stamped `'data'` (the one query that distinguishes data volumes from boot disks on the retention boundary — there is no delete), and a server-minted `volume_id`. Two keys are reserved and rejected loudly at accept: `attached_vm_id` (400 naming the mutate-attach path — `POST /v1/volumes/mutate` with `action: "attach"`; v1 creates standalone volumes only, the `--vlan` lesson: never silently drop a reserved key) and `seed_image_ref` (400; no seed path exists for standalone volumes). Accept-time checks, all 400-before-journaling: vocabulary; node capability via the shared `NodeRepository::node_storage_class_rejection` (the #516 composition, failing OPEN byte-exactly on unreported nodes — an unreported node never rejects, stord's open-time validation is the backstop; a classless request rejects on an LVM-only node, same as VM create); core-managed nodes rejected via `get_authority_mode` (the #378 mirror — the provisioning RPC is a legacy-path stord side effect, and on a core-managed node the single writer is Core, which cannot express a standalone volume); then quota inside the transaction (the storage column — the first direct storage-quota consumer outside VM creates, `vm_count_delta = 0`). Journaling is BFF-direct, mirroring `POST /v1/vms` (the adopted DP1): one `BEGIN IMMEDIATE` transaction writing `volumes` (with `owner_id = claims.sub` — the #386 lesson: an unstamped volume is admin-only and locks its own creator out), `volume_desired_state` (`'Pending'`, `attached_vm_id` NULL, generation 1), and an `Accepted` `CreateVolume` operation (idempotency key `create-volume-{volume_id}`) that the PR 1 orchestrator arm claims and dispatches as a provisioning open-with-size — on LVM nodes the dispatch creates a **real LV at create time**, not lazily at first attach, so operator-visible `lvs` output changes after the first create. Response mirrors VM create: `{accepted, task_id, volume_id, summary, next_refresh_path}`. **Created volumes are retained indefinitely** (no volume delete exists — DP11, tracked in #522). Drift flagged, not adapted: `enforce_user_quota`'s storage-usage sum counts only VM-attached volumes (it joins through `vm_desired_state.requested_by`), so a standalone volume does not accrue toward the user's `used` figure for *subsequent* creates — each create is still checked against the limit, but a user can stack standalone creates past `max_storage_bytes` in total; the design's DP6 assumed the sum would capture them automatically. New BFF-tier tests (`crates/chv-webui-bff/tests/volume_create_route.rs`) pin the design's PR-2 matrix: the happy-path row shapes (owner, kind, NULL class, Pending VDS with NULL `attached_vm_id`, Accepted `CreateVolume` operation), vocabulary 400, node-capability 400 with ZERO journaling across `volumes`/`volume_desired_state`/`operations` (the table-loop assertion pattern), the fail-open edges (unreported classes, unreported/legacy authority mode), core-managed 400, quota rejection (422, zero journaling), display-name rejection, `attached_vm_id` → 400 naming the attach path, `seed_image_ref` → 400, DP3 field validation (required `node_id`, positive bounded `capacity_bytes`), and unauthenticated/viewer → 401/403. chvctl and the UI's "Allocate Block" button follow in PR 3/4 of the decomposition. Design writeup (§5.1 adoption record, 2026-10-06, all 11 DPs as recommended; this is PR 2, must-follow-PR-1 satisfied at #523): [`docs/design/issue-513-volume-create-api.md`](docs/design/issue-513-volume-create-api.md). (#513)
- **Agent / control plane (volume-create dispatch carrier — issue #513, PR 1 of the adopted decomposition)**: the standalone volume-create surface's node-side carrier, landed dead-but-live with **no producer and zero behavior change** — nothing dispatches it until the BFF route lands (PR 2; the #379 PR 1 precedent). Concretely, four additive pieces: (1) **proto** — a `CreateVolume` RPC on the node `LifecycleService` beside `CreateVm`, with a `CreateVolumeRequest` mirroring `CreateVmRequest`'s shape (`meta` + required `node_id` + a `VolumeMutationSpec` whose `volume_spec_json` carries `{"size_bytes": N, "backend_class": C?}` — the size is the load-bearing #513 finding: the local backend's create-on-open only provisions on a sized open and an absent LVM LV without a size is refused, so a create that opens without a size mints a permanently un-attachable volume; the class key is the documented #511 wire-key seam, NULL class emits no key and never materializes `"local"`; the spec's `vm_id` is unused — `attached_vm_id` is deferred per DP4); (2) **node_client** — the CP-side `create_volume` dispatch method with a `volume_create_spec_json` producer pinned byte-exactly on both sides of the wire; (3) **orchestrator** — the `"CreateVolume"` dispatch arm, resolving the volume's capacity AND storage class in the existing claim query (the attach arm's single-round-trip discipline) and refusing to dispatch a create whose volume row carries no positive capacity; the arm joins the placement-schedulability set (a volume create places new storage, the VM-create discipline) and MUST precede the BFF route because the orchestrator actively Fails unknown operation types; (4) **agent** — the `create_volume` handler: open-WITH-size via `open_volume_with_options` (NOT the attach path's option-less open), the #379 DP5 class-dependent locator shaping (`/dev/mapper/{vg}-{vid}` for LVM, `{volume_id}.img` for local), safe-id rejection at the node boundary, the open handle cached per the legacy CreateVm branch, and **fail-closed on core-managed mode** (`unimplemented`, the #378/#495 single-writer posture — the orchestrator's Unimplemented fast-fail takes the refused operation terminal without retry). The CP-side gRPC lifecycle shim answers `unimplemented` naming DP1's adopted BFF-direct journaling decision (no second journaling pipeline). Tests: agent-tier pins the sized open + class + locator against the recording mock stord, the sizeless/unsafe-id refusals before any open, the CP-producer byte contract, and the core-managed refusal (joining the `core_managed_legacy_effectors_fail_closed` set); CP-tier pins the dispatch arm's exact `volume_spec_json` bytes for class-carrying and NULL-class volumes, the capacity-less retry-arm semantics, and the refusal's terminal fast-fail; stord-tier pins local create-on-open materializing the requested capacity. No BFF route, no chvctl change, no UI change, no migration — the diff touches no code outside the carrier's own seams. Design writeup (§5.1 adoption record, 2026-10-06, all 11 DPs as recommended, 4-PR decomposition; this is PR 1): [`docs/design/issue-513-volume-create-api.md`](docs/design/issue-513-volume-create-api.md). (#513)
- **BFF (migration read routes — issue #372, DP4b of the adopted design, PR 4 of the decomposition)**: two viewer-tier read routes over the live migration machinery — `GET /v1/migrations` (the most recent rows, newest first, `{items, total}`) and `GET /v1/migrations/{id}` (one flat row; an unknown id is a 404) — plain SELECTs over the existing `migrations` table (`0038_migration_operations.sql`): read-only, no journaling, no mutation-service involvement, any authenticated bearer. Item keys are the table's own column names (`migration_id`, `operation_id`, `vm_id`, `source_node_id`, `destination_node_id`, `phase`, `bytes_transferred`, `total_bytes`, `convergence_round`, `dirty_blocks_remaining`, `started_at`, `updated_at`, `completed_at`, `error_message`) plus one derived field, `cancel_requested` — the cooperative-cancel flag the admin-tier cancel route sets and the migration loop observes, surfaced so an operator can see whether a cancel landed. The GET + path-param shape follows the backup read routes (`GET /v1/backups/jobs[/:job_id]`), not the POST `/get` convention, matching the design's named paths. The routes are what `chvctl migrate status`/`list` now read (see the chvctl Changed entry) and also give a future UI migrations page its backend. New route tests (`crates/chv-webui-bff/tests/migrations_read_routes.rs`) pin authentication required, viewer-tier access, the empty-table shape, the seeded-row shape (including `cancel_requested` in both states), and the not-found 404; no existing route or field changed. Design writeup (§5.1 DP4b, adopted 2026-10-06): [`docs/design/issue-372-chvctl-bff-contract-drift.md`](docs/design/issue-372-chvctl-bff-contract-drift.md). (#372)
- **BFF (`POST /v1/tasks/get` — issue #372, DP6 of the adopted design)**: a single-task read route following the house `/get` convention (`vms/get`, `nodes/get`, `volumes/get`, `networks/get`): a JSON body `{task_id}` returns the single operation row nested under a top-level `detail` key whose item shape is byte-identical to the `POST /v1/tasks` list items (`task_id`, `status`, `operation`, `resource_kind`, `resource_id`, `actor`, `started_unix_ms`, `finished_unix_ms`); a missing `task_id` is a 400 and an unknown one a 404, exactly as the other `/get` routes treat their ids. Viewer tier (any authenticated bearer), read-only, no journaling — the route is what `chvctl task watch` now polls (see the chvctl Fixed entry) and also serves a future UI task-detail page. New route tests (`crates/chv-webui-bff/tests/tasks_get_route.rs`) pin authentication required, the 200 single-row shape, the missing-id 400, and the not-found 404; no existing route or field changed. Design writeup (§5.1 DP6, adopted 2026-10-06): [`docs/design/issue-372-chvctl-bff-contract-drift.md`](docs/design/issue-372-chvctl-bff-contract-drift.md). (#372)
- **chvctl (`vm create` capability flags — issue #372, DP9 of the adopted design)**: `chvctl vm create` can now express the full BFF create contract instead of a default-spec subset — four new optional flags mapping one-to-one onto the handler's payload fields (`handlers/vms.rs`): `--node <node_id>` (placement; absent keeps the first-enrolled-node default), `--storage-class <local|iscsi|ceph|lvm>` (the #379 storage-class surface the CLI previously could not reach — validated client-side against the single shared DP3 vocabulary `chv_hypervisor_api::resources::BACKEND_CLASSES`, the same list the BFF checks, so a typo fails locally with the vocabulary spelled out instead of a server round trip; the BFF's accept-time node-capability check from #516 remains authoritative), `--disk-size-gb <n>` (boot volume size, the handler's `volume_size_gb`), and `--cloud-init <userdata-or-@file>` (`cloud_init_userdata`, persisted to `vm_desired_state`; a leading `@` reads the userdata from a file, the curl convention). Without the flags the wire body is byte-identical to before — all four are optional-with-default on the server. The contract harness gains two rows: a green create on a node whose inventory reports `["local"]` (with node_id, storage_class, volume_size_gb, and cloud_init_userdata each asserted to round-trip onto the journaled rows) and the unoffered-class rejection (`--storage-class lvm` against a local-reporting node → 400 with zero journaled rows, mirroring the BFF-tier `vm_create_storage_class.rs` tests at the contract tier). Design writeup (§5.1 DP9): [`docs/design/issue-372-chvctl-bff-contract-drift.md`](docs/design/issue-372-chvctl-bff-contract-drift.md). (#372)
- **chvctl (contract-test harness — issue #372, PR 1 of the adopted decomposition)**: every chvctl request-building path is now pinned by a contract test that drives the CLI's real client code against the real BFF router — the root-cause fix for the #372 drift class (no test drove chvctl's request bodies against the BFF, so renamed fields, missing routes, silently-dropped keys, and hangs survived every refactor). The `chvctl` crate is split lib + bin (`src/lib.rs` exposing `client`/`commands`/`config`/`output`, `src/main.rs` a thin wrapper) so integration tests can invoke `commands::<group>::execute` directly — an internal refactor with **no behavior change**: the binary's CLI surface and wire behavior are byte-identical. The new `cmd/chvctl/tests/contract.rs` builds `AppState` exactly like the BFF's own integration suite (in-memory SQLite, `run_migrations`, a recording `MutationService` stub), serves the control plane's `admin_router` — which merges `bff_router` and mounts `/admin/migrations/{id}/cancel`, the route the repointed `migrate cancel` row needs (a `bff_router`-only listener would 404 that row even post-fix; a default `SharedConvergenceMetrics` instance suffices for construction) — on a real ephemeral TCP listener, and drives all 43 chvctl request paths through `BffClient` over TCP, asserting per row: the route and method exist (no 404/405), no missing-field 400, mutation-service forwarding with the expected method:args, and every display column chvctl prints existing as a key in a response item (the display-drift guard). Known drift at main is pinned as it behaves today, not silently passing: `user delete` (400 `missing user_id`, §2.1), the `storage` group (404 ×4, §2.2), the `migrate` group (404 ×4, §2.3), the `backup` group (404 ×2, §2.4), `task watch` (hangs — wrapped in a timeout with a poll-hit assertion, §2.5), `network create --vlan` (silently accepted-and-dropped, §2.6), and the phantom display columns on `task`/`network`/`volume`/`image list` (§2.7a) each carry a TODO referencing the design doc section and the PR that flips the row (PR 2 live fixes, PR 3 removals, PR 4 migrate reads). **No drift fixes are included** — no field renames, no removals, no new routes; the harness lands green-where-true, pinned-where-known, as the baseline. Design writeup (§5.1 adoption record, 2026-10-06): [`docs/design/issue-372-chvctl-bff-contract-drift.md`](docs/design/issue-372-chvctl-bff-contract-drift.md). (#372)

- **Storage (LVM enablement — issue #379, PR 3 of 3)**: LVM is now a reachable, VM-integrated storage class, completing the adopted #379 decomposition (design [`docs/design/issue-379-storage-class-dispatch.md`](docs/design/issue-379-storage-class-dispatch.md) §5.1; PR 1 #510 agent plumbing, PR 2 #511 CP carry). A node whose stord runs `backend_type = "lvm"` now serves the VM lifecycle end-to-end, and the operator contract is documented in [`docs/OPERATIONS.md`](docs/OPERATIONS.md) ("LVM Storage Nodes"): pre-provision the VG, set `backend_type` + `lvm_volume_group` in `stord.toml` with `stord_config_path` pointing the agent at the same file, keep the standard `device_allowlist = ["/dev/dm-*", "/dev/mapper/*"]`, seed images out-of-band (`qemu-img convert` onto the LV — LVM has no seed path by design), and reclaim LVs out-of-band (`stord` never `lvremove`s). Four decision points land here. **DP2 (create-on-open + fail-closed startup)**: `LVMBackend::open` of an *absent* LV with a size provisions it via the existing `create_receiving_volume` shape (`lvcreate`, sized from the volume's capacity — a VM boot disk carries its `volume_size_gb`); an absent LV *without* a size is rejected (`InvalidArgument` `size_bytes`), and so is any `seed_from` on an absent LV (the documented scope cut — the local backend's seed conversion has no LVM counterpart). stord itself fails closed at startup on two new guards: a present-but-unrecognized `backend_type` aborts (a typo'd `"lvv"` previously fell back to serving local-file silently), and `backend_type = "lvm"` against a VG that does not exist aborts (`vgs` check) instead of serving a backend whose every open fails at runtime; an *absent* `backend_type` still means `local` byte-exactly. **DP4 (real-class reporting + accept-time rejection)**: the agent learns the node's actual stord backend from the parsed `stord_config_path` file (the #385 pass-through key — not a new key, not directory probing; absent path or an unusable file degrades to `local` with a warn) and reports it in `NodeInventory.storage_classes` (single node = single class; `["local"]` on unconfigured nodes), threaded to the inventory reporter, the agent server, and both Core runtime constructors; the control plane persists the reported list and **rejects at accept time** — in the #495 `ensure_*` shape, before any journaling — a VM create whose disks request a class the node does not offer and a volume attach whose volume carries one, reusing the volume-node resolution discipline (InvalidArgument → HTTP 400 through the BFF; NULL/absent class means `local` and is always offered). **DP5 (dm-path locator contract)**: every LVM-class volume open — legacy reconcile create, legacy re-attach, the Core executor, the attach parser, and the legacy create RPC — now carries a `/dev/mapper/{vg}-{volume_id}` locator shaped from the same stord-config source (shared `chv_hypervisor_api::resources::lvm_locator`; VG defaults to `chv-vg`), the token shape the standard `device_allowlist` admits where the historical `{volume_id}.img` VM-dir path is denied; an explicit `locator` key in the attach spec still wins, and every non-LVM class keeps the historical locator byte-exactly. **DP7 (qualification surface)**: `deploy.sh` sets `stord_config_path` and gives the qual `stord.toml` the standard `device_allowlist`; m4.5-storage gains **Leg G** (VM-integrated LVM: backend flip via agent restart → `storage_class=lvm` VM create provisioning the LV via DP2 → out-of-band seed → boot/persist → teardown with residue assertions, on its own loopback VG), Leg C's truth is updated for the #385 pass-through (the respawned stord now execs the operator config; the sessions DB no longer relocates), and Leg F's root-gated suite grows the three DP2 tests (7 → 10, all passing on real loopback LVM). Non-scope, per the design: mixed-backend nodes, capacity reporting/scheduling, live backend migration, and the volume-create API (#372); snapshot/clone on LVM-class volumes stays behind #378's core-managed boundary. The end-to-end Leg G run on the qualification host is maintainer-qual (disclosed in the m4.5 evidence doc §9); the DP2 stord-layer contract is live-proven 10/10 locally. Closes #379.
- **Control plane / agent (node authority mode — issue #378)**: the control plane now knows each node's authority mode. The agent reports its `authority_mode` config value (a static per-process fact: `legacy`, `core-managed`, or `core-native`) as a typed `NodeInventory` proto field (`AuthorityMode` enum) at enrollment and on every ~30 s periodic inventory cycle, and the control plane persists it on a new nullable `node_inventory.authority_mode` column (migration `0057`; no backfill — existing rows stay NULL). The mode is consumed by the accept-time volume-op rejection below. Fail-open by construction: an unreported/NULL/unknown mode never changes any behavior — the agent's fail-closed dispatch remains the single-writer enforcement, and this carrier is observability/policy input only. An unspecified re-report never wipes an established mode (the upsert COALESCEs like the version columns); a mode flip at agent restart overwrites on the next report. Design writeup: [`docs/design/issue-378-accept-time-volume-op-rejection.md`](docs/design/issue-378-accept-time-volume-op-rejection.md).
- **Agent / observability (agent metrics export and histogram buckets — issue #702)**: the agent's Prometheus listener (`:9901`) now appends the process-global metrics registry, so the VM-operation and gRPC-server duration series the recording rules read are actually scrapeable there; previously only the agent's own collector registry was exported. `chv-observability` also applies the rule-backed duration bucket overrides to the BFF's `http_request_duration_seconds` (recorded in the control-plane process and exposed on `:9103`) and no longer discards earlier overrides if a bucket list is ever empty; the BFF and the recorder share one metric-name constant so the producer and the matcher cannot drift. No metric names, labels, or series semantics changed; the histograms render as buckets instead of summaries.
- **Agent / control plane (first-enrollment bootstrap result — issue #709)**: the bootstrap result for a first enrollment is now reported on the node identity the control plane just issued (the mTLS peer it authenticates as), so a successful first enroll records its bootstrap result instead of auditing a spurious denial. The enrollment persistence path also fails closed: a partial identity write or cache-save failure returns failure, resets `enrollment_complete`, and reports the failure on the issued identity. No wire or config change.
- **Agent / stord (detached session recovery — issue #711)**: deleting a VM whose volume was opened before an agent restart now closes the stord session. Detach marks the durable session `runtime_status = "detached"` (distinct from `open`, which is opened-but-attach-pending), and the post-restart delete drain, the legacy reconcile drain, and the tracked Core drain close every detached session for the volume after detaching; the sweep never touches a session still attached to a VM or a live `open` row. In-band stord `Result` errors from attach/detach/close are now surfaced instead of being treated as success, and a failed in-band attach closes the session its own open just created so it cannot strand an undeletable `open` row. The VM-delete drain never touches an `open` row because it is indistinguishable from a live attach-pending open. `DeleteVolume` closes every session for the volume that has no VM attached (open or detached) before calling stord's destroy, so a crash between open and attach — including a pre-upgrade detach that left `runtime_status = "open"` — cannot block the volume's deletion; a session still attached to a VM keeps the destroy refusal intact. If a VM delete's best-effort drain could not detach (for example stord was down), the row still names the now-dead VM; detach that volume from the named VM **before** attempting the delete — a delete attempt that fails this way leaves the volume tombstoned `'Deleting'`, which refuses the detach and replays the failed outcome on retry. The volume detach mutation now honors an explicit `vm_id` over the stored attachment, so the recovery can name the dead VM even after the control plane cleared `attached_vm_id`.
- **Qualification (fresh-host install/upgrade lane — issue #666)**: a `systemd-nspawn` fresh-host lane installs the candidate from the release tarball, the packages, and the published quick installer, then upgrades a previous release and re-runs the candidate installer over persistent state. The lane shares the host kernel and network namespace (no `/dev/kvm`), and its evidence template says so; it asserts the bring-up contract, login/node/WebUI/metrics reachability, the encryption-key source, data preservation across the upgrade, and the candidate installer's persistent-data guard. It is dispatched on a self-hosted runner, not in local CI. The post-publication run on `v0.4.0-rc.1` (run [42042149140](https://github.com/o3kio/chv/actions/runs/42042149140)) passed all four legs against the published release; the filled report is [`docs/evidence/production-readiness/v0.4.0-rc1/fresh-host-qualification.md`](docs/evidence/production-readiness/v0.4.0-rc1/fresh-host-qualification.md).
- **Control plane (credential encryption key-source observability — issue #336)**: startup logging now says which secret the S3 credential cipher was keyed from. A dedicated `CHV_ENCRYPTION_KEY` logs an info line; the legacy `CHV_JWT_SECRET` fallback — reached only by pre-#335 hosts and env-driven deployments without `/etc/chv/encryption.env`, since both install surfaces (`install.sh` and the package postinst) mint a dedicated key — now logs a startup **warning** stating plainly that S3 credentials are being encrypted under the JWT signing secret, that rotating `CHV_JWT_SECRET` will invalidate all stored S3 credentials (fail-closed `AuthFailed`, re-entry required), and pointing at the DR runbook for migrating to a dedicated key. Previously the fallback was completely silent at startup, and a routine JWT-secret rotation surfaced later as opaque S3 auth failures. The DR runbook (`docs/runbooks/control-plane-dr.md`) now documents how to restore or mint the dedicated key on a replacement host, and the fallback's rotation hazard with a zero-re-entry migration (copy the current `CHV_JWT_SECRET` value into `/etc/chv/encryption.env`, then rotate the JWT secret freely). Encryption behavior for configured keys is unchanged — same key derivation, same ciphertexts, same fallback semantics, no new config knobs. The one behavior delta is that a set-but-blank or whitespace-only key (and `from_key("")`) now fails closed instead of minting a cipher keyed by the blank value. Whether to drop the fallback entirely remains a maintainer decision tracked in #336.

### Changed
- **agent (metrics listener defaults to loopback — part of the lab-readiness review)**: when `metrics_bind` is unset, `chv-agent` now binds `/metrics` on `127.0.0.1:9100` instead of `0.0.0.0:9100`. An omitted key must never expose the Prometheus endpoint on every interface. The packaged configs and `scripts/install.sh` already set `127.0.0.1:9901` explicitly, and an explicit `metrics_bind` is honored verbatim (including `0.0.0.0`). **Upgrade note:** a hand-rolled agent config that omitted `metrics_bind` and relied on remote scraping will lose its target after upgrade; set `metrics_bind` to the scrape address you intend. A startup warning names the resolved bind.
- **agent runtime (Cloud Hypervisor lifecycle — #457)**: launch VMMs with `--no-shutdown`, so a clean guest poweroff leaves the VMM available for the next `/vm.boot`; unexpected VMM exits still use persisted-config re-spawn. Delete now requests `/vmm.shutdown`, verifies exit, and retains the identity-checked SIGKILL fallback. Force-stop containment is unchanged. Regression tests and the updated KVM qualification are linked from [`docs/evidence/issue-457-no-shutdown.md`](docs/evidence/issue-457-no-shutdown.md).
- **Supply chain (`rustls-pemfile` retired from the graph — issue #235 PR 2 of 2, closing the issue)**: the last three `rustls-pemfile` sites migrate to the PEM parser upstream folded into `rustls-pki-types` ≥ 1.9 (reached through the existing `rustls::pki_types` re-export — no new dependency; rustls already enables the parser's `alloc` gate). In `chv-stord-core`: `migration_server_rustls_config` (`src/server.rs`) now builds the client-CA root store and server identity via `CertificateDer::pem_slice_iter(..)` / `PrivateKeyDer::from_pem_slice(..)` over the in-memory PEM slices instead of `io::Cursor`-based `rustls_pemfile::certs`/`private_key`; the two migration mTLS test files (`migration_mtls.rs`, `migration_accept_loop.rs`) migrate their raw-connector builders the same way. **Behavior deltas (disclosed, both narrower or equal)**: (1) a key PEM containing no private key now surfaces as `Error::NoItemsFound` through the same fail-closed `ChvError::Internal` path the old `Ok(None)` case used (distinct message wording folds into the parse-error message); (2) section filtering is unchanged — `CertificateDer`'s iterator takes `CERTIFICATE` sections and `PrivateKeyDer::from_pem_slice` accepts PKCS#8/PKCS#1/SEC#1 key sections, exactly the set `rustls_pemfile` accepted. The dependency is dropped from `chv-stord-core/Cargo.toml`; combined with PR 1's removal of the tonic transitive edge, **the crate is absent from `Cargo.lock` entirely and `RUSTSEC-2025-0134` (unmaintained) no longer requires an exception** — the ignore entries are removed from both `deny.toml` and `.cargo/audit.toml`, each recorded as a dated removal note per the truth-discipline convention. Validation: `cargo build`/`cargo test --workspace`/`cargo clippy --workspace --all-targets -D warnings` green; `cargo deny check` green; `cargo audit` clean on the un-ignored config. Closes #235.
- **gRPC stack (tonic 0.12 → 0.14.6, prost 0.13 → 0.14.4, tonic-health 0.12 → 0.14.6 — issue #235 PR 1 of 2, the ruled target matrix; MSRV governed by the pinned 1.98.1 toolchain, which already exceeds tonic 0.14's MSRV — no toolchain change)**: the workspace-wide gRPC dependency line moves two minors. **Wire compatibility is unchanged by construction**: the `.proto` files under `/proto` are untouched, protobuf encoding and the gRPC protocol are version-independent of the Rust codegen — an old-binary/new-binary rolling deploy speaks the identical wire format; what changes is generated *Rust API* shape and the codegen crate itself. **The gen crates** (`chv-nwd-api`, `chv-stord-api`, `chv-webui-bff-api`, `control-plane-node-api`) swap `tonic-build 0.12` for **`tonic-prost-build 0.14.6`** in `[build-dependencies]` (the 0.14 codegen home; the old `tonic-build` name is no longer where generation happens) and gain the **`tonic-prost 0.14.6` runtime dependency** — generated service/client code now constructs codecs via `tonic_prost::ProstCodec`. Codegen API deltas absorbed: `compile_protos`' include parameter takes owned `PathBuf`s (`std::slice::from_ref(&proto_dir)`), and `tonic_health::server::health_reporter()`'s reporter methods take `&self` in 0.14 (two stale `mut`s dropped in the nwd/stord servers). **Feature remapping (disclosed)**: the old tonic `tls` feature no longer exists — 0.14 splits TLS by crypto provider (`tls-ring`/`tls-aws-lc`) plus optional root stores; CHV takes **`tls-ring`** (the ring provider the rest of the rustls stack uses: sqlx's `runtime-tokio-rustls`, the stord migration mTLS listener) and no root-store feature (every CHV TLS consumer loads CA/cert material explicitly from PEM files); `tls-connect-info` remains enabled via the TLS feature (the CP's peer-identity extractor reads `TlsConnectInfo` from request extensions). **The axum coexistence (disclosed, gated)**: tonic 0.14 moved multi-service composition (`Server::add_service` → `Router`) onto axum, and every CHV gRPC server composes at least health + its main service through it, so tonic's `router` feature is enabled and **axum 0.8.9 now coexists with the workspace's direct axum 0.7** — exactly the ruled "axum 0.7 unchanged, 0.8 co-move deferred to its own PR" posture. deny.toml's `deny-multiple-versions` gate on axum therefore gains one explicit `skip = [{ name = "axum", version = "=0.8.9" }]` entry pinned to the known tonic-pulled version (any other axum duplicate still trips the gate) with the removal condition recorded inline (the axum 0.8 co-move PR); the duplicate-version `warn` set grows accordingly (axum-core, matchit et al.). **rustls-pemfile / RUSTSEC-2025-0134 (reason shift, ignore retained)**: tonic 0.14 no longer pulls `rustls-pemfile` (upstream folded the PEM parser into `rustls-pki-types` ≥ 1.9) — the crate is now a *direct* dependency of `chv-stord-core` only (PEM parsing in `src/server.rs` + the migration mTLS tests), so the advisory ignore stays in both `deny.toml` and `.cargo/audit.toml` with the removal condition rewritten: **#235 PR 2** migrates those three sites to `rustls-pki-types::pem` and drops the dependency (the follow-up PR drops the ignore entries and closes the issue). Docs: `AGENTS.md`/ADR-014's codegen-name references updated; `docs/release/PIPELINE.md`'s MSRV-coordination note records that this upgrade needed no toolchain change. Cargo.lock regenerated for the new closure (+162/−128 lines: tonic 0.14 line in, axum 0.8.9 subtree in, `rustls-pemfile`'s transitive edges out). Validation: `cargo build`/`cargo test --workspace`/`cargo clippy --workspace --all-targets -D warnings` green; `cargo deny check` green (bans/advisories/licenses/sources); a new nwd daemon integration test (`grpc_health_endpoint_reports_serving`) pins that the composed health service still *answers* `Check` with `SERVING` (overall + `chv.node.nwd.v1.NetworkService`) through tonic 0.14's axum-backed router — startup alone does not prove responses after the composition move. Refs #235.
- **Agent (`chv-agent-core` sysinfo 0.30.13 → 0.39.6 — the real migration behind the parked dependabot bump, Refs #493)**: the host-telemetry dependency moves nine minors (crossing 0.31's crate feature split and `System::global_cpu_info` removal, 0.33's collection-refresh renames, 0.34's default-feature flip, 0.37's edition move, 0.39's MSRV 1.95 — satisfied by the pinned 1.98.1 toolchain), superseding closed #493, whose Cargo.toml/Cargo.lock-only bump could not compile because `global_cpu_info()` was removed in 0.31. Exactly one call site needed code: `metrics_server.rs`'s per-scrape collector reads `sys.global_cpu_usage()` instead of `sys.global_cpu_info().cpu_usage()`; `health.rs`'s pressure check compiles unchanged (`refresh_memory`/`total_memory`/`used_memory`/`Disks::new_with_refreshed_list`/`mount_point`/`available_space` all survive 0.39 intact). **Behavior preserved, verified empirically by running the identical access pattern under both 0.30.13 and 0.39.6 on the same host**: the memory getters still report bytes (`total_memory` = `/proc/meminfo` `MemTotal` × 1024, matching byte-for-byte; `used_memory` = total − available, the same formula both sides); a freshly-constructed `System` with a single `refresh_cpu_usage()` still yields the since-boot CPU average on Linux in both versions — a *second* refresh on one `System` instance is what `MINIMUM_CPU_UPDATE_INTERVAL` (200 ms) bounds, and the per-scrape collector never performs one, so `chv_agent_cpu_usage_percent` keeps its exact prior semantics; the disks collection still resolves the root mount's total/available bytes identically. 0.39's new cgroup awareness (`System::cgroup_limits`) does not feed the `total_memory`/`used_memory` getters on Linux (verified in the 0.39.6 source), so the memory metrics and the health-check memory-percentage threshold (90%) are unchanged. Cargo.lock diff confined to the sysinfo closure (`windows` 0.52 → 0.62 plus target-gated objc2/dispatch2 additions; Linux builds unaffected). No metric names, labels, HELP/TYPE lines, thresholds, or refresh cadence changed. Refs #493.
- **WebUI (kit-3 toolchain-matrix major — issue #234, the coupled frontend toolchain jump; supersedes the parked dependabot majors #488/#489/#490/#491)**: `ui/` moves the whole build-toolchain matrix in one coordinated change, because the pieces peer into each other and no partial order installs cleanly (the same coupling the #315 vitest-5 entry deferred to this matrix). The move, per the maintainer ruling on the matrix:

  | Package | From | To |
  |---|---|---|
  | `@sveltejs/kit` | 2.70.3 | `^3.0.1` |
  | `vite` | 6.4.4 | `^8.3.3` |
  | `@sveltejs/vite-plugin-svelte` | 5.1.1 | `^7.3.1` |
  | `typescript` | 5.x | `^6` |
  | `@sveltejs/adapter-node` | 5.x | `^6.0.0` |
  | `@sveltejs/adapter-static` | 3.x | `^4.0.0` |
  | `engines.node` | (none) | `>=22.17` |

  `svelte` stays `^5.57.1` (lockfile 5.57.2), `vitest` stays 5.0.3, and `@playwright/test` stays 1.63 — deliberately unmoved; each rides a compatible range across the matrix and moving them is out of scope. **The rollup pin situation, disclosed**: vite 8 is rolldown-based (rolldown ~1.2.11, no rollup dependency or peer) and adapter-node 6.0.0 has zero dependencies, so post-migration nothing in the tree consumes rollup at all — the #550 reconciliation's `rollup` 4.64.0 devDependencies pin and the four `@rollup/rollup-linux-*` optionalDependencies pins (dependabot additions from the initial import, runtime-inert since #550 aligned them) are **removed**: keeping them would be exactly the runtime-inert dependency class #550 reconciled away. Verified post-install: no rollup anywhere in the tree; vite resolves rolldown. **Lockfile discipline**: regenerated fresh (the old lockfile could not install against the new peers) and then surgically reverted to the old resolution everywhere outside the toolchain closure, so the only lockfile movement is the matrix's own dependency set (kit/plugin/vite/TS/adapters, svelte 5.57.2, `cookie` 0.6 → 2.0.1, the rollup/esbuild subtrees replaced by the rolldown/lightningcss closure, and `magic-string` re-nesting) — the #550/#315 surgical-reversion precedent. **Config migrations, each forced and file-for-file disclosed in the PR body**: `ui/svelte.config.js` deleted, its kit config (adapter-static options verbatim) folded into `sveltekit()` plugin options in `ui/vite.config.ts`; `ui/tsconfig.json` rewritten to extend `$app/tsconfig` with `types: ["node", "$app/types"]` (kit 3 requires the generated `$app/types`; TS 6 defaults `types` to `[]`); `$lib` → `#lib` subpath imports (166 specifiers across 193 files — kit 3's # imports convention, with a matching `imports` map in `ui/package.json`); `$app/stores` → `$app/state` with `page`/`appPage` read semantics, `$app/environment` → `$app/env`; `goto` option renames (`replaceState` → `replace`, `{keepFocus, noScroll}` → `{reset: false}`, `invalidateAll: true` → `refreshAll: true`); `$env/dynamic/public` → kit 3's `defineEnvVars` module (`ui/src/env.ts`, both `PUBLIC_CHV_API_BASE_URL` and `PUBLIC_ARCHITECTURE_DESIGNER_CANVAS_DISABLED`); `page.url.searchParams` copied to `new URLSearchParams(...)` before `.toString()` at the 8 call sites (kit 3's `ReadonlyURL` typing). **No behavior change by design**: the mutation-compliance guard's regexes move with the rename (`$lib` → `#lib`, `invalidateAll` → `refreshAll` in pages) with strictness preserved — the `'\\$lib/api'`-exact assertion was vacuous before and after (disclosed; kept equivalent shape). Validated by the full local ladder on the migrated tree: `npm ci` clean, `npm run build` green in **both** adapter modes (adapter-static committed form and adapter-node swap-and-boot — `GET /` returns 200 from `node build/index.js`), `npm run check` 0 errors/0 warnings, `npm test` 35 files / 290 tests matching the main baseline exactly, and the full Playwright E2E suite 46/46 green locally against the mock BFF (CI's exact shape: `MOCK_BFF_PORT=8888` mock BFF + `BFF_BASE_URL=http://localhost:8888 npm run test:e2e`), covering the Architecture Designer flows end-to-end (canvas drag-add/edge-drawing/persistence, YAML side panel, plan generation/expiry/blocked, apply happy-path and destructive confirmation, drift, fleet check, starters). **E2E flake fixed in passing, disclosed**: the two VM-list filter tests could fail on a fill issued before the SPA's initial client navigation settled — `goto()` fired mid-navigation is dropped and the URL never gains `?query=`; reproduced 4-of-6 on pristine origin/main (the pre-migration toolchain), so pre-existing, not a migration regression — the tests now wait for a data-driven row before filling (the same wait the file's first test already implied), and the once-flaked skeleton CTA test passed 5/5 in isolation and in the final full run, left untouched. CI needs no workflow change: every workflow's `node-version: '22'` pin resolves the latest 22.x (≥ 22.17) and the root Dockerfile's `node:22` tag moves with upstream. The parked dependabot majors #488 (adapter-node 5.5.7 → 6.0.0), #489 (vite 6.4.4 → 8.3.2), #490 (kit 2.70.3 → 3.0.0), and #491 (adapter-static 3.0.10 → 4.0.0) are superseded by this matrix as landed; they should be closed as superseded, not merged. (#234)
- **WebUI (rollup binary-pin reconciliation — post-merge second pass of #550; the four runtime-inert `@rollup/rollup-linux-*` pins)**: `ui/` carried four direct `optionalDependencies` pins `@rollup/rollup-linux-{arm64,x64}-{gnu,musl}` at 4.64.0 since the initial mvp1-ready import (f1ae8caf — dependabot additions, not a deliberate later security pin) while rollup core stayed locked at 4.60.1 — so both consumers (the root rollup used by vite, and adapter-node's) resolved the nested `node_modules/rollup/node_modules/@rollup/rollup-linux-*@4.60.1`, and the root 4.64.0 pins were runtime-inert: nothing ever loaded them, and every dependabot bump of them was a no-op on the loaded binary. Reconciled by aligning: rollup is now an explicit `devDependencies` pin at **4.64.0** (`ui/package.json` + lockfile), so its platform-binary `optionalDependencies` resolve the root-level 4.64.0 copies — the four nested duplicate `node_modules/rollup/node_modules/@rollup/*` lockfile entries are gone (verified post-install: `require.resolve('@rollup/rollup-linux-x64-gnu', {paths:[<rollup dir>]})` resolves the root copy; no nested shadow). The lockfile churn is exactly the bump's own dependency set: the hoisted `@rollup/rollup-*` platform binaries 4.60.1 → 4.64.0, `@types/estree` 1.0.8 → 1.0.9 (dropping svelte's nested dedupe copy), and rollup 4.64.0's new `@napi-rs/lzma-linux-x64-gnu@1.5.1` optional dep. **Disclosed**: this changes the binary actually loaded at build time from 4.60.1 to 4.64.0 (a minor bump) — validated by the full local UI suite (`npm ci && npm run build && npm run check && npm test`: build green, check 0 errors/0 warnings, 35 files / 290 tests, matching the main baseline; CI runs build/check only, not the vitest suite, hence the local run). (#550)
- **WebUI (vitest 3 → 5 test-framework migration — issue #315, the PR #309 dependabot major deferred past the v0.3.0-rc window)**: `ui/` moves vitest 3.2.7 → 5.0.3, crossing both majors' breaking-change lists (4.0: pool/workspace/coverage reworks, module-runner replacing vite-node, mock-name and invocation-order changes; 5.0: `clearMocks` on by default, hoisted-mock strictness, `pretty-format` test titles, unawaited-async-assertion failures, Node ≥ 22.12 / Vite ≥ 6.4 floor). **Companion moves, exactly two, both forced by vitest 5's peer requirements**: vite 5.4.21 → 6.4.4 (vitest 5 no longer bundles vite — it is a required peer at `^6.4.0 || ^7.0.0 || ^8.0.0`; 6.4 is the oldest satisfying line, deliberately not 7 — that is #234's matrix) and @sveltejs/vite-plugin-svelte 4.0.4 → 5.1.1 (its ^4 peer range admits vite 5 only; @sveltejs/kit 2.70.3 already peers vite ^6 and did not move). The lockfile diff is confined to those three subtrees (vitest's bundled-dep reshuffle — @vitest/runner, vite-node, tinypool and co. removed, chai 6 / tinybench 6 and co. added; vite's esbuild 0.21 → 0.25; the plugin's inspector 3 → 4) — an initial full lockfile regeneration that re-resolved unrelated subtrees (browserslist, whatwg-url, svelte patch) was redone surgically so no package outside the vitest/vite/plugin closure moved. **Config migration**: the suite uses none of the removed surfaces (audited: no `workspace`/`projects`, no `poolOptions`/`maxThreads`, no `deps.inline`, no browser mode, no coverage config, no `bench`, no `test.sequential`, no third-argument test options, no deprecated entrypoints), so the single adaptation required is `ui/vite.config.ts` gaining `/// <reference types="vitest/config" />` — vitest 5 no longer leaks the `test`-property module augmentation of vite's `UserConfig` through its index types, and `svelte-check` fails without the reference (the vitest-documented form). **Default-flip audit, disclosed**: vitest 5 enables `clearMocks` by default (mock call history cleared before every test); the suite passes 290/290 unchanged because every mock-history assertion is scoped within a single test (no cross-test accumulation, zero `beforeAll` hooks in the tree), so the new default is accepted as the going-forward posture rather than pinned back to `false`. **CI Node floor**: vitest 5 requires Node `^22.12.0 || ^24.0.0 || >=26.0.0`, so the six UI-path Node setups (ci.yml `ui` and `e2e`, integration-kvm.yml, package-pr.yml, package-nightly.yml, release.yml) move 20 → 22. The dependabot semver-major ignore rule for vitest is removed from `.github/dependabot.yml` per the issue's acceptance criteria (it never blocked security updates). **Validation**: fresh `npm ci`; `npm test` — 35 files / 290 tests green with ZERO test-source changes (no test deleted, skipped, or weakened — none needed it); `npm run check` — 0 errors / 0 warnings; `npm run build` — green; Playwright e2e — 44/46 with the same two sandbox-flaky failures the untouched main baseline produces (both pass in isolation on both trees). Non-scope: the #234 toolchain matrix (vite 7, svelte majors, playwright majors), the parked dependabot majors #488–#491, any non-vitest-required upgrade. Closes #315. (#315)
- **Shared constants (volume-capacity ceiling de-duplication — issue #513, PR 3, carried NIT from the #526 review)**: the 64-TiB volume-capacity ceiling now has ONE definition instead of three constants in two units — a single `MAX_VOLUME_BYTES` (bytes) in `chv_hypervisor_api::resources`, beside `BACKEND_CLASSES` in the shared-vocabulary home, with every other site deriving from it: the BFF's `handlers/volumes.rs` create route (bytes, previously a local literal), the GiB-denominated `MAX_VOLUME_SIZE_GB` in `handlers/vms.rs` and `handlers/templates.rs` (previously independent `64 * 1024` literals), and chvctl's client-side `--disk-size-gb` mirror in `commands/vm.rs` (previously a local literal mirror with a cross-reference comment). **No behavior change — disclosed as de-duplication only**: the value is byte-identical everywhere (64 TiB; the GiB derivations evaluate to the same `64 * 1024` the local literals held), pinned by a new `chv-hypervisor-api` unit test asserting both scales, and the full BFF and chvctl suites pass unchanged. The point is the same constant-of-record discipline as the #379 vocabulary list: a future ceiling change is now one edit instead of four coordinated ones that could silently diverge (the exact three-constants-in-two-units drift the #526 review flagged). (#513)
- **chvctl (`migrate` command group repoint — issue #372, DP4 + DP4b of the adopted design, PR 4/final PR of the decomposition)**: all four `migrate` subcommands now drive routes that actually exist — every one of them 404'd from introduction against BFF routes that were never registered (#372 §2.3), so there is no working invocation to lose; the subcommand names, arguments, and output conventions are unchanged, only the routes behind them. **`migrate start <vm_id> <target_node>`** now sends the vm-mutate migrate body (`POST /v1/vms/mutate` with `{vm_id, action: "migrate", target_node_id}`) — the exact path `chvctl vm migrate` already drove; the two are equivalent entry points, and the response carries the `task_id` for `task watch`. The old body's `target_node` wire key was read by nothing (its route did not exist). **`migrate cancel <migration_id>`** now calls the control plane's admin-tier `POST /admin/migrations/{id}/cancel` — **admin role required** (an operator-role token gets a 403) and the server must be a CP admin endpoint, not a plain BFF bind, both disclosed in the cli-spec; the cancel is cooperative and best-effort (the migration loop observes the flag at a safe point and rolls back), and the response's `outcome` distinguishes a fresh `requested` from the `already_requested`/`already_terminal` no-ops. **`migrate status`/`list`** now read the new viewer-tier `GET /v1/migrations[/{id}]` routes (see the Added entry), printing the `migrations` table's real column names — the old list read a `migrations` response key the BFF never served and printed phantom `source_node`/`target_node`/`status`/`progress` columns. The contract harness's 4 migrate rows flipped from 404 pins to green end-to-end assertions (start forwards `migrate_vm` to the mutation service; cancel asserts the cooperative-cancel flag actually lands on the seeded row; list asserts the printed columns exist in the response items) — the suite is now 39 rows, **all green, zero pinned-broken rows**: the #372 campaign's terminal state, after which any future CLI↔BFF drift fails the suite outright instead of waiting for a human to notice. The admin router's cancel route and the vm-mutate path are consumed, not redesigned (one route-registration fix was required — see the Fixed entry). Design writeup (§5.1 DP4/DP4b, adopted 2026-10-06): [`docs/design/issue-372-chvctl-bff-contract-drift.md`](docs/design/issue-372-chvctl-bff-contract-drift.md). (#372)
- **chvctl (behavior change — `task watch` exit semantics, issue #372, DP6)**: a watch that previously hung forever (polling a list route that ignored the task id and never matched a terminal status) now exits — 0 on `Succeeded`, non-zero on every other terminal status, and non-zero at the `--timeout` bound (default 900 s) for a task that never reaches one. Scripts keying on the old never-terminating behavior (e.g. relying on manual interruption) will see the command return; automation parsing its output gets a bounded, truthful result instead of a hang. The 404 for a task id that does not exist also surfaces immediately instead of looping.
- **Control plane / agent (attach spec wire format — issue #379, PR 3 of 3, disclosed)**: the NULL-class volume-attach `spec_json` the control plane sends is now `{}` (the empty JSON object) instead of the empty byte sequence. PR 2 disclosed that the historical empty payload never parsed at the agent's attach seam at all — `serde_json::from_slice` on empty bytes is an EOF error, so the design doc's "the parser always takes the defaults" was inaccurate at the letter — and deliberately preserved the empty bytes to keep the carry PR wire-neutral. With LVM-class attach dispatch now real, a NULL-class attach must actually reach the agent's open, so the producer emits `b"{}"`: still no `backend_class` key, still no `"local"` string materialized, the agent's absent-field default resolves it exactly as before, and an explicit `locator` key in the spec remains authoritative. **Behavior change, disclosed**: the agent-side payload for a class-less attach is now two bytes (`{}`) instead of zero — semantically identical (defaults apply either way at the parser), but a byte-diff-visible wire change; the pinned tests that asserted the empty bytes were updated, and the design doc's §2.1 census carries a dated correction. A pre-#379 agent receiving `{}` parses it and applies the same defaults, so version skew is safe in both directions (the old producer's empty bytes were already unparsable and rejected at the agent's attach seam with `invalid_argument` and no open — unchanged by this PR).
- **Control plane / agent (storage-class dispatch carry — issue #379, PR 2 of 3)**: the volume's storage class now travels end-to-end from the operator to the agent's volume opens, completing the carry half of the #379 decomposition with **zero behavior change for unclassed volumes**: NULL/absent still means `local` everywhere and is never materialized into any spec or payload — a volume with no class produces a byte-exact empty attach `spec_json`, exactly as today, and every pre-existing volume opens identically (PR 1's agent seams are unchanged). Concretely: the BFF VM-create payload (`POST /v1/vms`) accepts an optional per-disk `storage_class`, validated against the single DP3 vocabulary (`local`, `iscsi`, `ceph`, `lvm` — now exported from `chv-hypervisor-api::resources` beside PR 1's `DEFAULT_BACKEND_CLASS` as the one shared home; an unknown value is a 400 before anything is journaled) and persisted on the existing `volumes.storage_class` column (no migration; the column predates this PR); the CP's VM-spec build selects `volumes.storage_class` into the agent disk model; both attach-dispatch surfaces — the orchestrator's `AttachVolume` tick dispatch and the BFF's volume-attach mutation path — populate the agent attach `spec_json` through one shared helper that emits `{"backend_class":"<class>"}` when a class is set and the empty byte sequence when it is not (the locator key is deliberately absent: class-dependent locators are PR 3's DP5); and the Core `StorageAttachmentRef` gains the optional, serde-defaulted `backend_class` field (a pre-#379 attachment JSON deserializes identically, and the new field round-trips through the `deny_unknown_fields`-guarded `try_from` — proven by serde both-ways tests), threaded from the agent disk spec through the legacy Core adapter, carried keyed-only-when-present through the agent NodeCache projection and the core-activation import migration so a post-#379 cache re-imports cleanly. The Core runtime's volume open consumes the per-attachment class with PR 1's node-level default as fallback, so an agent fed a classless spec still dispatches exactly `local`. Clone carries the source's class through the #501 clone transaction. No LVM enablement in this PR: stord is untouched, no capability reporting or create-on-open (DP2/DP4/DP7 are PR 3), and the volume-create API co-designed with #372 (DP6) is not included. One observation, disclosed: today's empty attach `spec_json` does not parse as JSON at the agent's A4 seam at all (`serde_json::from_slice::<Value>(&[])` is an EOF error; the design doc's "the parser always takes the defaults" was inaccurate at the letter) — the NULL-class byte-exact-empty choice preserves that existing behavior rather than changing it, and nothing in this PR depends on it parsing. Second PR of the #379 decomposition (design: [`docs/design/issue-379-storage-class-dispatch.md`](docs/design/issue-379-storage-class-dispatch.md), §5.1 decision 2026-10-05); PR 1 landed the agent-side plumbing, PR 3 enables LVM end-to-end.
- **Agent (storage-class dispatch groundwork — issue #379, PR 1 of 3)**: the agent's volume opens now resolve the stord backend class from the disk spec instead of a hardcoded `"local"` literal, defaulting to `local` when the field is absent — groundwork for per-volume storage-class dispatch with **zero behavior change**: no producer sets the field yet (the control-plane carry is PR 2), so every open still dispatches exactly `"local"` byte-for-byte. Concretely: the agent disk-spec model (`DiskSpec`) gains an optional, serde-defaulted `backend_class` field (purely additive — a pre-#379 spec JSON deserializes identically, and the name matches what the attach handler's `spec_json` parser already reads); the four class-writing open sites — the legacy reconcile VM-create open, the legacy re-attach loop, the Core executor's volume open, and the legacy `CreateVm` RPC branch — all thread the resolved value instead of the inline literal, with the Core executor's value carried as a node-level runtime default (`CloudHypervisorCoreRuntime::with_default_backend_class`, default `local`, unwired in production) until PR 2's `StorageAttachmentRef` field lands. The attach handler's `spec_json` parser stays the default seam (absent key → `local`). Locator shaping is unchanged (still `{volume_id}.img` for every class — class-dependent locators are PR 3's DP5), stord is untouched, and the control plane is untouched. First PR of the #379 decomposition (design: [`docs/design/issue-379-storage-class-dispatch.md`](docs/design/issue-379-storage-class-dispatch.md), §5.1 decision 2026-10-05); PR 2 carries the class through the CP spec models and attach dispatch, PR 3 enables LVM (create-on-open, capability reporting, locator contract, qualification).
- **Control plane (behavior change — Unimplemented dispatch fast-fail, issue #378 §7 follow-up)**: the orchestrator's dispatch-retry machinery no longer retries an operation whose dispatch was refused with gRPC `UNIMPLEMENTED` — it now fails terminally on the first dispatch. Previously every error class was retried identically on the 10/20/40 s backoff curve (4 attempts, ~70 s): for `Unimplemented` — terminal-class by definition, since a verbatim retry can never succeed unless the agent binary changes — this produced ~70 s of retry noise before an opaque `Failed/DISPATCH_FAILED` with the agent's clear refusal text buried in the exhaustion message. The node client now preserves the error's identity (`ChvError::Unimplemented`, a typed variant — no status-text string-matching) instead of flattening every tonic status to `Internal`, and the tick handler bypasses its retry arm for that class so the terminal `Failed` row written at dispatch time (`error_code: UNSUPPORTED_BY_AGENT`, carrying the agent's own refusal message, e.g. "snapshot_volume is unsupported in core-managed mode") is never resurrected to `RetryPending` by `mark_for_retry`. **Blast radius, disclosed**: this applies to every `Unimplemented` dispatch (~25 refused legacy RPCs behind the Core authority — the four volume surfaces of #495 plus VM snapshot/restore, resize, attach/detach, coredump, overlay, and the rest), not just volume ops; terminal-class handling is universally correct for `UNIMPLEMENTED`, which is the approved design. Affected surfaces now reach `Failed/UNSUPPORTED_BY_AGENT` immediately instead of after retry exhaustion; other error classes (`Unavailable`, `DeadlineExceeded`, `Internal`, transport) retry byte-for-byte as before, and the agent-side fail-closed enforcement is untouched (this is retry-machinery only). Version-skew note: no current RPC produces a transient `Unimplemented` (all current producers are static fail-closed gates; recent contract growth was additive fields, not new methods), but a future CP dispatching a genuinely new RPC to a not-yet-upgraded agent during a rolling upgrade would now fail fast instead of retrying into success — the 10/20/40 s curve cannot bridge a rollout window anyway; the operator re-issues after the upgrade. One deliberate convention, disclosed: a `MigrateVm` dispatch refused with `Unimplemented` lands terminal under the migration arm's own code — `MIGRATION_FAILED`, not `UNSUPPORTED_BY_AGENT` — with the agent's refusal text carried in `error_message` (same `unimplemented: …` Display rendering as the single-node surface — only the terminal code differs); the migration path keeps its terminal-code convention and only shares the tick's retry-bypass. Design writeup §7: [`docs/design/issue-378-accept-time-volume-op-rejection.md`](docs/design/issue-378-accept-time-volume-op-rejection.md). Refs #378.
- **Control plane (behavior change — issue #378)**: volume snapshot, restore-snapshot, delete-snapshot, and clone against a **core-managed** node are now rejected at accept time with `InvalidArgument` (HTTP 400 through the BFF, message "volume snapshot/restore/snapshot deletion/clone is not supported on core-managed nodes") instead of being accepted with HTTP 200 and then failing ~70 s later after the orchestrator's dispatch retries exhaust against the agent's fail-closed `Unimplemented`. The check runs in the CP lifecycle BEFORE any journaling — a rejected request leaves no `operations` row, no `volume_desired_state` intent, and (clone) no phantom target volume row — and uses the same node resolution the dispatch uses (the volume's node; for clone, the source's placement node). Legacy-mode and unreported-mode (NULL) nodes are byte-for-byte unchanged (fail-open; the rejection fires only on a definite `core-managed` report). **Behavior change, disclosed**: automation that previously parsed the 200 "accepted" response from these four surfaces on core-managed nodes now gets an immediate 400 — that is the fix (the 200 was a lie; the op always failed), but scripts keying on the old shape will see the difference. chvctl surfaces the 400 message through its existing error path. In-flight ops accepted before the fix run the old bounded retry path to `Failed/DISPATCH_FAILED`; pre-existing journaled `snapshot_op` intents are untouched (flagged in the design doc's residual risks). The `Unimplemented` fast-fail in the orchestrator retry machinery (stop retrying refused RPCs for every surface) is deliberately NOT included — separate follow-up, wider blast radius (~25 refused RPCs), tracked in the design doc §7. (#378)
- **Storage (stord, behavior change — migration TLS accept-loop hardening, follow-up to #402/#479)**: the migration receiver's chv-owned TLS accept loop now bounds how long a connection may sit in its handshake. An accepted TCP connection that never sends a ClientHello used to pin one spawned handshake task plus its file descriptor forever, and the exposure scales linearly with connection count (slow-loris on the migration port); the loop now closes such connections after a fixed 30 s handshake timeout. **Behavior change, disclosed**: an idle migration-port connection is now closed after 30 s instead of hanging open — tonic's internal handshake path (which this loop replaced in #479) had no timeout either, so this is parity hardening of a loop chv now owns, not a regression, and it only observes and closes: a legitimate handshake is a handful of round trips over an already-established TCP connection (loopback proof tests complete in single-digit milliseconds), so the timeout never fires for a real peer. The timeout is logged at info level with the peer address and nothing more (`migration TLS handshake timed out; closing connection`), deliberately below the warn level of an mTLS rejection — a peer that never started a handshake was not rejected by policy. It is a named constant, not a config knob: there is no operational tuning story (30 s is orders of magnitude above any legitimate completion time), and the loopback tests exercise the behavior through a duration-parameterized test seam instead. Also new observability: a handshake that completes *after* the server was shut down (shutdown raced a completing handshake) now logs at debug level (`migration TLS handshake completed after server shutdown; connection dropped`) instead of dropping the finished stream silently, so an operator can tell a raced shutdown apart from an mTLS rejection. mTLS enforcement is untouched — same mandatory `WebPkiClientVerifier`, no `allow_unauthenticated()`, rejected-handshake warn lines unchanged in content and level; the timeout and the debug line only observe and close, never admit. New tests pin all four behaviors: the sender-abort rejection leg (`received fatal alert: UnknownCA` — the exact rustls 0.23 rendering the #402 changelog documents, previously asserted nowhere), the timeout closing a silent connection (with a positive leg proving legitimate handshakes complete under the same shortened timeout), the shutdown-race debug line, and >64-concurrent-handshake + mid-handshake-disconnect churn (no drop, no wedge, every disconnect observed exactly once). (#479 follow-up)
- **Storage (stord, behavior change — issue #401)**: a destination-only stord is now expressible. Previously `migration.enabled = true` made the *client* identity mandatory (`client_cert_path`, `client_key_path`, `ca_cert_path`, `dest_server_name` all required), so a stord that should only ever *receive* migrations could not be configured without minting and maintaining a client identity it would never use (found in the M4.6 qualification, which carried an unused client identity as a workaround). The two migration halves are now independently optional under `enabled = true`: omitting all four client fields configures a destination-only stord whose outbound migration actions fail with the sender's existing `failed_precondition` error (unchanged no-plaintext-fallback behavior); omitting all receiver fields keeps the existing source-only stord. Each half remains all-or-nothing within itself (a partial half is still a startup error), `enabled = false` with any field anywhere in the section is still a startup error (#393/#395 semantics), and `enabled = true` with *neither* half configured is a new startup error — an enabled migration section that configures nothing is a misconfiguration, previously masked by the client-fields requirement. Behavior change boundary: the only configs whose outcome changes are ones that are startup errors today (destination-only) and now start; nothing that starts today stops starting — source-only, both-halves, disabled-clean, and all error cases (partial halves, `enabled = false` contradictions, unreadable/invalid/mismatched material) are byte-for-byte the same validation paths. Operators wanting a destination-only stord: set `enabled = true` plus the four receiver fields and drop the client identity entirely (example in `docs/examples/stord.toml`).

### Removed
- **chvctl (`network create --vlan` — issue #372, DP7, user-visible)**: the flag is gone. The VLAN capability does not exist at any layer — no `vlan_id` column in the store, no `vlan` field read by the BFF's create handler, no UI field, no nwd support — and the flag was silently dropped by the server, the exact failure mode #372 names. Invocations using `--vlan` now fail at argument parsing instead of silently creating a network without the VLAN. The contract-harness row pins the removal at the argument-parsing tier (a re-added flag flips it red). Real VLAN support is tracked separately in #517 and will restore the flag only when the capability actually exists end-to-end.
- **chvctl (`storage` command group — issue #372, DP3 of the adopted design, user-visible)**: `chvctl storage list|show|create|delete` are gone. All four subcommands 404'd on every invocation since their introduction — they target `/v1/storage/pools[...]` routes that were never registered (the BFF serves `POST /v1/storage-pools` and `/v1/storage-pools/create`, a different path and vocabulary entirely), and the backing `storage_pools` catalog is a #379-era phantom surface nothing in provisioning reads or writes (#379 C4/residual 5). Repointing was explicitly declined in the design: it would require two new BFF routes (per-pool get, delete) and a `--backend`→`--pool-type` rename, and would lend CLI credibility to a catalog nothing provisions from — the #444 precedent (dead `upgrade` group) applies. **The removal is CLI-surface only**: the BFF's `/v1/storage-pools` routes and the UI's storage pages (`ui/src/routes/storage`, calling `listStoragePools`/`createStoragePool`) are unchanged. The catalog's own fate (making it truthful or removing it) belongs to #379's deferred Option B, tracked in #514. Invocations now fail at argument parsing with "unrecognized subcommand" instead of a 404 — louder and truthful; scripts carrying the muscle memory must stop calling the group (there was never a working invocation to lose). The 4 contract-harness rows left the suite with the group (45 → 39 rows). Design writeup (§2.2/DP3): [`docs/design/issue-372-chvctl-bff-contract-drift.md`](docs/design/issue-372-chvctl-bff-contract-drift.md). (#372)
- **chvctl (`backup` command group — issue #372, DP5 of the adopted design, user-visible)**: `chvctl backup list|run` are gone. Both subcommands 404'd on every invocation (`GET /v1/backups` and `POST /v1/backups/run` were never registered), and the design's regrounded basis goes further: a live `BackupWorker` scaffold exists, but its `execute_job` is a guaranteed-fail no-op — every claimed job is terminally Failed (first `RetryPending`, then `Failed` after the worker's 3-retry 60/120/240 s backoff, ~7 minutes from claim) — and the production-readiness declaration says plainly "Backup is not DR." A repointed `backup run` would hand the operator a surface whose every invocation ends in a worker-Failed job, implying a capability that does not exist; any future backup-executor design must build on (or replace) the existing worker scaffold, and that design is the reopen trigger (design §8) — until then no CLI verb may imply one. **The removal is CLI-surface only**: the BFF's `/v1/backups/jobs|schedules|restores` routes, the UI's backup catalog pages (`ui/src/routes/backup-jobs`), and the `BackupWorker` itself are unchanged. The DR runbooks' `chvctl backup` steps were rewritten to the API equivalents they already documented. Invocations now fail at argument parsing with "unrecognized subcommand"; the 2 contract-harness rows left the suite with the group (45 → 39 rows). Design writeup (§2.4/DP5): [`docs/design/issue-372-chvctl-bff-contract-drift.md`](docs/design/issue-372-chvctl-bff-contract-drift.md). (#372)
- **BFF / CP stub API / UI / store (the phantom `storage_pools` catalog — issue #514, the follow-up to #372's CLI-side removal, user-visible)**: the whole catalog is gone, completing the coherent verdict #514 asked for. The `POST /v1/storage-pools` (list) and `POST /v1/storage-pools/create` BFF routes, the CP stub API's `/api/v1/storage-pools` GET/POST endpoints, `handlers/storage.rs`, and the **`storage_pools` table itself** (migration `0058`, the `0056_drop_firewall_rules` discipline) are removed — old clients invoking the removed routes now receive **404** (no working consumer beyond the removed UI ever existed; the storage inventory lives at `/volumes` and `chvctl volume list`). What the catalog was: written only by an operator-facing create route that accepted an invented `pool_type` string **defaulting to `'localdisk'` — a value outside the #379 DP3 backend-class vocabulary** — with operator-supplied capacity, connected to no provisioning, no placement, and no stord configuration; nothing on any runtime path ever read it to place or create a volume. Its only readers were the list routes and the UI surface, itself already unreachable: `ui/src/routes/storage/+page.ts` has 307-redirected `/storage` → `/volumes` since long before #372 (`d6836446`, 2026-04-17), so the page component, `CreateStoragePoolModal`, the BFF client (`lib/bff/storage.ts` + endpoint + types), the legacy API client's `createStoragePool`, a never-populated `storagePools` search source, and a dead `pools` prop on the templates flow were all dead code — removed with it. The live `/storage` → `/volumes` redirect **stays** (old bookmarks keep working; the page component becomes an explicit never-rendered stub). The truthful storage inventory is `/volumes` (volumes + backend class via the #379 storage-class surface), and the fleet-wide datastore surface the architecture tooling consumes reads `node_inventory.storage_classes` (the reported, never-fabricated class list, #546) — neither touches this table. Rows in the table, if any, were operator-entered fiction no runtime ever acted on; dropping them loses no live configuration. Deliberately untouched, disclosed: the legacy VM/Node type fields (`storage_pool_id: ''`, `resources.storage_pools: 0` — inert display fields in the legacy API shapes, not catalog readers) and the `backup` catalog (a separate surface with its own tracker). The chvctl contract-harness comment that recorded "the BFF's `/v1/storage-pools` routes stay" is updated to record this removal. Closes #514.

### Fixed
- **Agent (`chv-agent` host-resource health wiring — issue #562, Option 1, maintainer-adopted 2026-10-08)**: the dormant host-resource pressure path is live. `check_host_resources` — the 90% memory / 5 GB root-disk threshold check in `chv-agent-core/src/health.rs` — was dead code in the shipped agent: never invoked, so the `HealthAggregator` was fed only stord/nwd/journal state, and the `/metrics` series `chv_agent_memory_pressure` / `chv_agent_disk_pressure` always emitted 0 (the #558 review's probe 3c, pre-existing and unrelated to that migration). The agent's 5 s tick now takes one pressure sample and feeds both consumers the aggregator was designed for: `HealthAggregator::update_resource_pressure` (so `derive_node_state` sees it) and `MetricsState`'s two pressure fields (updated in the same end-of-tick block as the rest of the metrics state, so the gauges and the derived node state always agree on which sample they saw). **Behavior change, disclosed**: a TenantReady node whose root mount drops below 5 GB free or whose memory usage exceeds 90% now derives Degraded — the state machine's existing but previously-unreachable arm (`health.rs`'s TenantReady/Degraded transitions have consulted `has_resource_pressure` all along; the input was simply never fed) — and a Degraded node with healthy daemons/journal recovers to TenantReady when pressure clears, so the degrade is a flap with a floor, not a ratchet. The transition flows through the existing state-transition telemetry (the `StateTransition` event names the from/to pair; the pressure check's own warn lines carry the thresholds and readings), and the consecutive-failure escalation to Failed is unchanged. **The persistent-pressure consequence, disclosed**: clearing pressure recovers TenantReady (a flap with a floor, not a ratchet) — but pressure that *persists* drives the pre-existing Degraded-escalation loop: 6 stagnant-Degraded ticks (~30 s, the `FAILED_THRESHOLD` path that already cycles persistent daemon failures) transition the node to `Failed` with a Critical event, the Failed recovery arm ignores pressure (so the node re-ramps HostReady→…→TenantReady in ~4 ticks) and degrades again — a resource-constrained but daemon-healthy node therefore oscillates all the way to Failed roughly every ~55 s, with recurring Critical `StateTransition` events; any alert gated on `chv_agent_node_state{state="Failed"}` would fire repeatedly. That oscillation shape is the pre-existing escalation machinery, not new code — the wiring makes it reachable through the pressure input; a hysteresis/escalation redesign is out of scope. Thresholds are hysteresis-free — a host hovering exactly at 90% memory can flap TenantReady↔Degraded on the 5 s cadence; inherent to the pre-existing design, unchanged, and disclosed here. No monitoring rule under `monitoring/rules/` references either pressure series (verified at merge time), so no alerting behavior changes — the gauges become truthful for existing scrapers, nothing new fires. The scrape-time host collector (`metrics_server.rs`) keeps its own sample for the byte counters: one sysinfo read per tick plus one per scrape, the per-scrape precedent. Thresholds, series names, HELP/TYPE lines, and the tick cadence are unchanged; core-native mode (which serves no metrics endpoint and builds no aggregator) is untouched. New unit tests pin the previously-untested aggregator arms: memory pressure alone degrades TenantReady, disk pressure alone degrades TenantReady, cleared pressure recovers Degraded → TenantReady, persistent pressure blocks the Degraded recovery, and an unfed pressure input stays a no-op (the pre-#562 posture, kept as the library-contract floor). Closes #562. (#562)
- **Docs (post-#559 second-pass residue — the pre-kit-3 vocabulary survivors in living docs and code comments; documentation only; no code change)**: the kit-3 toolchain migration (#559, edec9d76) renamed the WebUI import specifier `$lib/` → `#lib/` (the `imports` map in `ui/package.json`) and the invalidation API `invalidateAll` → `refreshAll` (from `$app/navigation`), but a cluster of guidance/prose still demonstrated the old vocabulary — a contributor copying the "Correct" examples landed broken imports. Living docs, direct corrections, no dated markers: (1) root `README.md`'s stack line still said "SvelteKit 2" — the only current-facing versioned stack line (the Node 22.17 floor line in the same file was already updated) — now SvelteKit 3. (2) `CONTRIBUTING.md`'s Frontend State-Management/Compliance mutation-rule guidance — six lines: the `mutateWithRefresh()` source specifier, both specifiers in the ✅/❌ examples, and the three `invalidateAll` mentions including the compliance-break warning — now demonstrates the migrated tree's exact idiom (`#lib/stores/mutation.svelte.ts`, `#lib/stores/api-cache.svelte.ts`, `import { refreshAll } from '$app/navigation'`). (3) `AGENTS.md`'s mutation rule ("never call `invalidateAll()`…") now names `refreshAll()` — this fulfills #559's PR-body claim that the AGENTS.md vocabulary moved with the API; AGENTS.md was in fact not in #559's diff, the facts-vs-tree discrepancy this PR corrects. (4) `docs/specs/component/webui.md`, the live component spec — four `$lib/` specifiers and the two `invalidateAll` mentions in the Forbidden/violation list. (5) Five `ui/` prose comments still said `$lib/…` (`mutation-compliance.test.ts`, `starter.test.ts`, `StarterCloneButton.svelte`, and the e2e `architectures-starters.spec.ts` header ×2 — the sweep's own find, same class). Dated record, marker not rewrite: ADR-046's (formerly ADR-004-WebUI) Accepted (2026-04-15) invariant keeps its original `invalidateAll` sentence untouched and gains a dated correction marker (`[Corrected 2026-10-08, #561:]`) noting the API renamed to `refreshAll` in #559. Untouched by rule: the dated plan docs (2026-04-17 ×2, 2026-06-09 ×2), `docs/production-readiness-report.md` (2026-06-26), all `docs/evidence/` records, the frozen CHANGELOG history, `ui/activity_check_4.txt` (a captured svelte-check log from the pre-migration tree), and the mutation-compliance guard's regexes/test names that deliberately pin BOTH `invalidateAll` and `refreshAll` (regression guard, not residue). A repo-wide claim-class sweep (`$lib/`, `invalidateAll`, `SvelteKit 2`, `$app/stores` across tracked files) found no other living survivor; every hit is folded, marker-treated, or frozen-cleared. (#559)
- **Docs (post-#555 second-pass residue — the falsified release-status notes + the quick path's tier-gate tracker; documentation only; no code change)**: three corrections across `docs/DEPLOYMENT.md` and `docs/install/from-github-release.md`, each a verified finding from the independent second pass over the just-merged #550/#551/#552/#555 wave (the third folded from the PR review round). (1) The "Quick Start (One-Liner Install)" section's prerequisite note (written at #454, d522b633, when no stable release existed) still said "No stable release has been published yet (the only existing release is the rolling `nightly` pre-release, which carries `.deb`/`.rpm` packages but no release tarball), so this path activates with the first stable release — until then the installer exits early with that explanation" — falsified by reality: **v0.3.0 is a published stable release** (GitHub API: `prerelease=false`, 17 assets including the `chv-0.3.0-linux-amd64.tar.gz` tarball and its `.sha256` sidecar), and the adjacent #555 Quick Install section below it documents installing from those same tagged releases. The note now states the live truth — v0.3.0 is the current stable release, tagged releases are the artifact source, and the `nightly` pre-release is never selected — discloses the one remaining true limitation of the get.cellhv.com path (the endpoint itself is not stood up yet; see the Hosting section), and cross-references the Quick Install section so the two one-liner sections tell one story (living doc, direct correction, no dated marker — the same treatment the earlier residue bundles gave stale floors; the section's other content — the one-liner commands, the network-defaults table, the installer step list — is untouched). (1b) The same-class survivor in `docs/install/from-github-release.md`'s status blockquote (same #454 vintage): it still said the version-pinned URLs and release tarball "become available with the **first stable release** — none has been published yet, so `releases/latest` and `releases/download/v<version>/...` currently return 404" and that the all-in-one installer "exits early with this same guidance on its default `latest` path until a stable release exists" — both false for the same reason (`releases/latest` resolves v0.3.0; the tarball sidecar URL serves HTTP 200; the installer's default `latest` path resolves 0.3.0 and installs it). The blockquote now states the live truth with the same living-doc treatment (nightly stays development-only; the explicit-version per-tag-diagnostics failure path is kept for tags with no Release; build-from-source stays the offline alternative; the rest of the doc — the release-type table, download/verify/install sections — is version-generic and untouched). A repo-wide claim-class sweep ("no stable release", "first stable release", "exits early", "returns 404" and phrasings thereof) found no other living survivor: the remaining hits are the frozen dated evidence snapshot under `docs/evidence/production-readiness/v0.3.0/`, the dated 2026-05-11 first-release-readiness audit, an ADR's forward-looking pre-1.0 API-stability milestone (`docs/specs/adr/014-api-evolution.md` — not an assertion about current release state), the frozen historical CHANGELOG entries, and `scripts/install.sh`'s still-valid 404-fallback comment (intentionally untouched). (2) The Quick Install section's tier-label gate named only the #447 container package-smoke leg (#549) as the gate shape — nothing tracked the quick path's own qualification leg; the gate now names **#556** (the fresh-host end-to-end qualification leg for the quick-install path, the #482 follow-up, filed as this path's live tracker) as the leg that gates the label, keeping #549 as the gate-shape precedent it was already doing. (#555, #556)
- **Docs (final second-pass residue of the medium-tier campaign — README prerequisite floor + orphaned `ui/Dockerfile`; documentation + dead-file deletion only; no code change)**: two leftovers from the #553 bundle's class, each the same stale-floor-assertion shape. (1) The root `README.md` Prerequisites still said "Node.js 20+ and npm" — stale since #548 (merged as dd06c066) moved vitest to 5 (Node `^22.12` floor) and all six CI workflow Node pins to `node-version: '22'`; the line now reads "Node.js 22+ and npm" (living doc, direct correction, no dated marker — the same treatment #553 gave CONTRIBUTING.md and the release docs). (2) `ui/Dockerfile` is deleted (maintainer ruling 2026-10-07: DELETE): the file is orphaned — no workflow, Makefile target, script, or compose file references it (`docker-compose.yml`/`docker-compose.prod.yml` build every service from the root legacy `Dockerfile` with `context: .`), and it pins `node:20-alpine`, stale since #548's Node-22 floor. The root `Dockerfile` (referenced by compose) is untouched. (#546, #547, #548)
- **Docs (medium-tier disclosure bundle — the post-merge second passes of #546 and #547 plus #548's review; documentation only; no code change)**: three stale-disclosure corrections bundled as one PR, each flagged by a review or second pass after its originating fix merged. (1) `docs/DEPLOYMENT-ARCHITECTURE.md` §2.2, §5 UC-3, and §8 D3 — plus, folded from the PR review's probe of the same live-gate class, `docs/DEPLOYMENT.md`'s package-mode deployment-status blockquote and Notes tier-label bullet, and `docs/PACKAGING.md`'s `chv-controlplane` serving-path paragraph — named "the #447 container package-smoke leg" as the tier-label gate for the controlplane-served WebUI: #447 closed on the code delivery (merged as #547, d2a0dd39), so the gate now has a live tracker: #549. All six references are repointed to #549 with a dated close note ("#447 closed 2026-10-07"); the surrounding text, the tier labels themselves, and the other #447 references (decision provenance, the install.sh re-qualification leg) are untouched. (2) `docs/design/issue-379-storage-class-dispatch.md` §2.5 item 2 still stated `list_datastores` "always returns empty" and "the datastores surface is dead code as operated" — #546 (merged as ca2315fa) made the surface live: the string-array parse yields class-named entries with unknown (`Option`) capacities (never fabricated), `DATASTORE_NOT_FOUND` is suppressed for classes a node offers, and the capacity check downgrades to a warning on unknown capacity (`Some(0)` still blocks). The house-style `[Corrected 2026-10-07, #546:]` marker is appended beneath the stale statement (frozen text untouched), and the same-form marker is added at the three other spots the second pass flagged that still counted the datastores surface among the dead: Option B's "what changes" (the delete-or-repair choice), the "three dead surfaces" list, and §9 residual-risk item 5 — plus disclosed judgment calls left unedited: the DP4/§8 "fleet-datastores repair deferred to B" statements remain true for the capacity half, and Option B's reopen trigger (vacuous `DATASTORE_NOT_FOUND` checks) is a maintainer reopen decision, not restated here. (3) `CONTRIBUTING.md`, `docs/release/self-hosted-runner-requirements.md`, and `docs/release/local-release-commands.md` still said Node.js 20 while #548 (merged as dd06c066) moved all six workflow Node pins 20 → 22 and vitest 5 requires Node `^22.12` — all three corrected to Node 22 (living docs, direct correction, no dated marker): "Node.js 20+" as a stated minimum is stale because a Node-20 contributor cannot run `npm test`; the runner checklist provisions the hosts whose workflows pin `node-version: '22'`; and the local-release UI build runs the #548 toolchain (vite 6.4.4 / vite-plugin-svelte 5 / vitest 5). (#546, #547, #548, #549)
- **architecture-validate + architecture-reconcile (fleet datastores — issue #514, the 2026-10-07 follow-up ruling; supersedes #542's STOP branch, which stands as the frozen record of the interim state)**: the ruled repair is now real. `DatastoreInfo.capacity_gb`/`free_gb` are `Option<u64>` — unknown capacity is representable, so #542's blocker (required `u64`, inexpressible without fabricating a number) is resolved, and its truth-pin `list_datastores_string_array_blob_stays_empty` is deliberately FLIPPED (the flip is the point): `list_datastores` now parses the string array enrollment actually persists (`["local","lvm"]` — `chv-controlplane-service/src/enrollment.rs`), each class string becoming a datastore entry named by the class with `kind` = the raw class string and capacity/free = `None` — NEVER a fabricated number; the never-fabricate prohibition stands (a zero or invented number in place of `None` fails loudly, pinned by the flipped test and the check tests below). The object shape `{name, kind, capacity_gb, free_gb}` (no production writer persists it; tests only) keeps parsing with numbers → `Some` and absent fields → `None` — its old `.unwrap_or(0)` defaults were fabrications and are gone, and cross-host aggregation now treats any unknown term as an unknown aggregate (`Some + Some = Some`, otherwise `None`, order-independently — a same-name class string poisons an existing numeric aggregate whichever host is visited first) instead of summing over a hole. **Check semantics, with the coupled behavior change disclosed prominently**: when `free_gb` is `None` the `DATASTORE_INSUFFICIENT_CAPACITY` verdict downgrades to a non-blocking WARNING naming the unknown capacity (the `*_complete`-flag precedent — `backup.rs`, `network.rs`, `permissions.rs`), while `Some(0)` remains a REAL "full" and still blocks; and because class-named entries now exist in the live set, an architecture naming a class a node offers no longer hits blocking `DATASTORE_NOT_FOUND` — previously the dead parse yielded an empty live set so EVERY planned datastore blocked on NOT_FOUND. That is the truthful direction (the node DOES offer the class; the BFF's own create-path capability check has keyed off the same reported classes since #516), with the capacity check's warning as the honest "fit not verified" residue. Both changes are pinned (`datastore_unknown_capacity_downgrades_to_warning` — warning, non-blocking, no NOT_FOUND; `datastore_zero_free_capacity_still_blocks`). **Kind vocabulary, drift flag 3 resolved by disclosure not mapping**: class strings (`local`, `lvm`) and the baseline's `DatastoreType` wire kinds (`qcow2-dir`, `ceph-rbd`, …) are disjoint vocabularies; the derivation keeps kind = the raw class string (an invented class→wire-kind mapping would be a lie), so a baseline carrying a wire kind against a live class-named datastore can mint a kind-changed drift finding — judged defensible drift signal (the kinds genuinely differ) and pinned by `class_named_live_datastore_kind_mints_finding`; a provenance tolerance for the seam would be an unruled redesign of the drift comparison and stays flagged in #514. The persisted `InventorySnapshot` wire shape is serde-read compatible (persisted numbers → `Some`; `#[serde(default)]` covers absent), and no consumer tier beyond the two architecture crates changed (the plan diff is name-keyed and capacity-insensitive; drift deliberately does not diff capacity). Non-scope: capacity reporting (#515), the `storage_pools` decision (#514 item 3), any enrollment/controlplane-service change. (#514)
- **Docs (post-merge second passes of #543 and #544 — disclosure corrections, documentation only; no code change)**: two stale-posture statements corrected where merged fixes had superseded them. (1) The #384 design doc (`docs/design/issue-384-physical-table-generation-guard.md`) still described the BFF network delete as `DELETE FROM networks` with the NDS `ON DELETE CASCADE` (§2.5 writer census, row N3) and the late-fragment resurrection risk as an open residual (§8) — both written pre-#544. #544 (fixing #499, merged 2026-10-07) superseded the cascade with a retained-row terminal `'Deleting'` NDS tombstone that the fragment upserts refuse at the SQL level on both conflict arms, closing the resurrection window. Both spots now carry the house-style dated `[Corrected 2026-10-07, #544:]` marker appended beneath the stale statement; the frozen original text is untouched. (2) `validate_snapshot_or_clone_name`'s doc comment (`crates/chv-stord-core/src/handlers.rs`) still said the composed backend filename is `{volume_id}-{name}.img` for both snapshots and clones — post-#540 (merged as #543) that shape is snapshot-only; clones embed as the carrier `{clone_id}.img`. The comment now states both current shapes (a code comment, corrected directly — no dated marker; no behavior change, the validation itself is unchanged). (#543, #544)
- **architecture-reconcile (fleet datastores parse — issue #514, the 2026-10-07 ruling's STOP branch; documentation + pin, zero behavior change)**: the dead `list_datastores` surface no longer lies about itself in its own docs. The parse's comments claimed the agent inventory blob carries a JSON array of `{ name, kind, capacity_gb, free_gb }` objects — no writer persists that shape: enrollment persists the agent's report as a JSON array of class STRINGS (`["local","lvm"]`, `chv-controlplane-service/src/enrollment.rs`), so string items never yield a `name` and `list_datastores` has always returned empty as operated (the #514 filing). The module and function comments now state the persisted reality, the dead status, and the blocker, and a new test pins an enrollment-realistic string-array blob to the empty result, so the status quo is enforced rather than silently drifting. **The ruled repair is STOPped, disclosed**: the ruling (map each class string to a datastore entry with name/kind from the class, capacity unknown) required representing unknown capacity, and `DatastoreInfo`'s `capacity_gb`/`free_gb` are required `u64` — unknown is inexpressible without fabricating a number, and a fabricated `free_gb: 0` is load-bearing harm, not a white lie: the fleet check emits a BLOCKING `DATASTORE_INSUFFICIENT_CAPACITY` error whenever planned disk GB exceeds free, so zero-capacity entries would flip today's truthful blocking `DATASTORE_NOT_FOUND` ("not present in fleet inventory") into a lying blocking "has 0 GB free" — the ruling's zero-capacity-lie branch verbatim. The truthful repair needs the capacity fields made `Option<u64>` first, which is a `chv-architecture-validate` contract change with its own ruling to make (what the capacity check does with unknown — the existing `*_complete`-flag precedent downgrades to warning rather than blocking — and the `InventorySnapshot` wire shape, which the BFF persists via `InventorySnapshotRepository`); that decision stays tracked in #514. The object-shape parse and its aggregation test are retained untouched (the shape is never persisted by any writer — only this crate's own test constructs it; removing it would be the issue's Delete option, not the ruling), and no enrollment/controlplane-service file is touched. (#514)
- **Control plane (late network-fragment resurrection — issue #499, the #522 volume-tombstone mirror for networks)**: a late agent network fragment can no longer resurrect a deleted network. `POST /v1/networks/delete` used to `DELETE FROM networks` and let `network_desired_state`'s `ON DELETE CASCADE` remove the desired-state row — so "deleted" was row-absence, and any in-flight agent fragment carrying the network's id re-created the whole shape through the fragment upsert path (`apply_network_desired_state` → `upsert_network_with_exposures`, whose `ON CONFLICT` arms journal over whatever exists): a network the operator deleted came back to life with the fragment's spec, silently, hours later, with no operator action and no journal entry saying why. The fix is the #522 DP1 tombstone pattern and the #535 S1 SQL-level guard, composed: **the delete KEEPS the rows and writes a terminal tombstone** — one `BEGIN IMMEDIATE` transaction that keeps every existing guard (the attached-VM 409, the legacy-tombstone nic GC, the vni soft-release+delete), explicitly deletes the derived state the cascade used to remove (`network_exposures`, `vm_nic_desired_state`, `vni_allocations` — the cascade no longer runs), and upserts the NDS row to `desired_status = 'Deleting'` with `desired_generation + 1` and the deleter stamped as `updated_by` (the vms.rs:977 mirror; tolerates legacy networks that never had an NDS row). **The physical `networks` row is retained, disclosed as load-bearing**: `network_desired_state.network_id REFERENCES networks ON DELETE CASCADE`, so keeping the tombstone requires keeping its anchor — the same retention the volume delete adopted for the `volumes` row, with the same read-side consequences. **The guard is SQL-level, fail-closed, both arms**: the fragment upsert (`upsert_network`, `upsert_network_with_exposures`) and the status patch (`set_network_status`) each run `refuse_network_write_if_deleting` inside their transaction — an NDS row with terminal `'Deleting'` refuses the write with `StoreError::Conflict` ("network is deleting"), never journals, never re-asserts the physical row, never re-lands exposures; the fragment path surfaces it as a `DesiredStateRejected` event (fail-closed: a rejected fragment is never silently swallowed). **Every read that meant "deleted" as row-absence is now the NULL-safe predicate** (`desired_status IS NULL OR desired_status != 'Deleting'`): the BFF's list/get/update/delete existence checks, `vms.rs` id- and name-resolution plus the cidr-collision listing (with a NEW tombstone-collision 409 in the implicit-create branch — naming a deleted network from a VM create is refused as "has been deleted", not implicitly re-created), `templates.rs` network-exists plus the same 409, `overview.rs` counts, the service tier's `mutate_network` lookup (a missing network now 404s instead of the old 500), `NetworkRepository::list`, `fabric_planner::load_network` (closing the vtep `allocate_vni` path), and the orchestrator's `network_drift` query. **Residuals, disclosed**: `network_observed_state` rows linger under a tombstone (nothing reads them once the NDS row is terminal); networks deleted by the PRE-fix code (rows fully gone) cannot be retroactively tombstone-guarded — a late fragment for one of those still resurrects, but no such fragment can exist for a network deleted before the fragment machinery unless it is already in flight, the same boundary #522 disclosed; and `update_network`'s existence-check-to-write race is benign (it never touches `desired_status`). Tests: the store suite pins the guard (fragment upsert refuses a tombstone, still applies to a live network, stale generation unchanged, status patch refuses), the service suite pins the end-to-end resurrection (delete → late fragment through `apply_network_desired_state` → `Conflict`, `DesiredStateRejected` journaled, tombstone intact) and the fabric-planner compile refusal, and the BFF suite pins the tombstone landing + read exclusions + repeat-delete 404, the VM-create 409, and the late-fragment store-level refusal. Closes #499. (#499)
- **Control plane (overlay fan-out partial-success roll-up — issue #502, the folded review finding of the terminal-cause work)**: a partial-success all-refusals `UpdateOverlay` fan-out now records which nodes APPLIED, not just which refused. Since the #498/#500 fast-fail work, when every per-node failure in the fabric fan-out is an `Unimplemented` refusal the operation fails terminally on the first dispatch (`Failed` / `UNSUPPORTED_BY_AGENT`) with a per-node roll-up in `error_message` — but the roll-up was built from the failures list alone, so in the shape where some nodes applied their fabric plan and only the failing nodes refused, the terminal record listed only the refusals: an operator (or the #530 surfaces rendering `error_message` verbatim — task detail, TaskTimeline, `chvctl task watch`) could not tell partial application from a whole-cluster refusal, and nothing anywhere recorded the applied set (the per-node ack was logged at info and dropped). The fix is at the roll-up construction: `OverlayManager::send_fabric_update` now collects the applied node ids alongside the failures (both are known at roll-up time by construction — the fan-out attempts every plan and observes each ack), and the all-refusals `Unimplemented` reason appends an applied clause when the set is non-empty — the message now reads "…refused by all N failing node(s): <per-node refusal text>; applied on M node(s): <ids>". The journaled terminal row carries it through the existing `error_message` write in `dispatch_update_overlay` unchanged — no new field, no BFF/UI/chvctl change (the #530 pass-through discipline: enriching the message content needs zero client work, and the applied/refused distinction renders wherever `error_message` renders). **Shape stability, disclosed**: the pure all-refusals message (nothing applied) is byte-for-byte unchanged — the applied clause is appended only when the set is non-empty — and the mixed-failure aggregation (`Internal` + the shared retry curve) and the all-applied path (no terminal failure) are untouched. New orchestrator test pins the partial-success case end-to-end (terminal on first dispatch, both sets named in one message, zero retries, no resurrection), and the existing all-refusals test now also pins that its message keeps the refusals-only shape. Refs #502 (open — the metrics/dashboards/alerts half of the terminal-cause surfacing remains tracked there).
- **Storage (stord local backend clone dest — issue #540, the clone backing-file locator alignment; maintainer ruling 2026-10-07)**: a cloned volume's data is now reachable at attach and reclaimable at delete. The stord local backend's clone materialization (`prepare_clone`, dispatched from the agent's `clone_volume` handler with the request's `target_volume_id` as the clone name) used to copy the source's backing file to `runtime_dir/{source_id}-{clone_id}.img` — a name no open path in the tree ever produced (the #513 create carrier, the #539 standalone attach, and the #522 destroy all navigate `{volume_id}.img`; A1 attaches vm-dir-nested; A2 relative `{id}.img`), so a clone's data was unreachable at attach for EVERY clone (attaching one create-on-opened a fresh EMPTY file at whichever locator the attach path resolved) and the #522 delete reclaimed the wrong file for `'data'`-kind clone targets while the clone's real data leaked on the node forever. **The fix (stord-backends only — the control plane already emits `{clone_id}.img` for 'data' volumes post-#539, which is the whole point)**: `copy_volume`'s dest is now the caller-composed filename, and the clone caller passes the target's CARRIER locator `{clone_id}.img` — so clone targets join the same locator vocabulary as create/attach/destroy. The snapshot path keeps the legacy `{volume_id}-{snapshot_name}.img` byte-exactly (the name `restore_snapshot`/`delete_snapshot` navigate); only the clone dest changed. The LVM backend had the same defect one tier down (its clone LV was named `{source_id}-clone-{name}` while every LVM open/attach/health/resize path and the #522 destroy navigate `/dev/{vg}/{volume_id}` by the volume's OWN id) and is fixed the same way: the clone LV now carries the target's own id. **What this makes true, by kind (the ruling's scope)**: standalone (`'data'`-kind) clones are now fully navigable end-to-end — post-#539 their attach opens `{clone_id}.img` (the CP producer emits the carrier locator for `'data'` volumes) and the #522 delete's destroy reclaims it, the clone's real data, correctly. Embedded/NULL-kind clones' data also now lands at the vocabulary-consistent name, but their attach paths (A1 vm-dir-nested, A4 bare-id) still do not navigate `{clone_id}.img` — a PRE-EXISTING breakage this fix does not touch, disclosed as residue (giving embedded volumes a coherent locator story is its own future decision); embedded clone targets remain refused by the #522 delete's DP6 kind gate regardless. **The id-collision question (the issue's question 2), verified**: `{target_id}.img` cannot collide with an existing volume's carrier file — the clone transaction's target id is guaranteed fresh against the `volumes` table by the #384 strict-insert transaction (`materialize_clone_target`'s `INSERT … ON CONFLICT DO NOTHING` fails closed with Conflict for any target id that already has a row, pinned by `test_materialize_clone_target_fails_closed_on_existing_target`; the lifecycle's accept-time pre-check rejects it with a 400 first for non-replay requests), and volume rows are NEVER deleted (#522 DP1 tombstone-only) — so no volume that has ever held a `{id}.img` carrier can be aliased by a clone target; the BFF create carrier mints its own id server-side (`gen_short_id`), and on LVM a genuine name collision fails loudly in `lvcreate` rather than clobbering. **Residue, disclosed (both by the ruling, the #533 stray-population precedent)**: clones materialized BEFORE this fix keep their data at the unreachable `{source_id}-{clone_id}.img` — no sweep, because the field population is unknowable from the tree and a sweep would hard-code the bug's artifact into a reclaim contract; and the embedded-clone attach locator gap above. Pins flipped/added: the backend's own `local_backend_prepare_clone_raw_file` and the stord smoke test's `prepare_clone_smoke` (both pinned the old name — they now pin `{clone_id}.img` AND that the old name is not minted), the root-gated LVM real test's clone LV name, and a new agent-tier end-to-end lifecycle test (the #539 pattern extended over the clone: create the source → clone → attach the CLONE with the CP producer's standalone spec bytes → detach → delete, asserting through the recording mock stord that the clone dispatch threads the target id, the clone's attach open lands on `{clone_id}.img` — the file `prepare_clone` materialized, byte-identical to the source per the backend pin — and the destroy reclaims exactly that file, with the source never closed or destroyed). Rollback: revert restores the `{source_id}-{clone_id}.img` dest — newly cloned volumes return to the unreachable-name world (no data loss; the pre-existing state) and the flipped pins flip back. (#540)
- **Control plane (standalone-volume attach locator — issue #533, the #513 design's §8/DP2 locator guard; unblocks the #522 delete's clean reclaim)**: attaching a standalone local volume no longer mints a stray second backing file. Since #513, `POST /v1/volumes/create` journals a `CreateVolume` operation whose agent carrier opens the volume at the RELATIVE `{volume_id}.img` locator under stord's runtime dir (the A2/A10 shape); but the attach path — the orchestrator's `AttachVolume` dispatch and the BFF's `POST /v1/volumes/mutate` `action: "attach"` — opened the volume through the agent's A4 parser default, the BARE volume id, whose option-less create-on-open provisions a SECOND default-size file at `runtime_dir/{volume_id}` and permanently orphans the carrier-minted one. Consequence for #522: the delete's DP4 destroy targets the create carrier's locator exactly (by design, never the attach path's stray), so deleting an attached-then-detached standalone volume reclaimed the carrier file but left the stray on the node forever — the #522 design's §2.4 disclosure, closed by this fix. **The census (the issue's ask)**: the discriminating signal is `volumes.volume_kind` — the #513 create route's DP8 stamp `'data'` is the only production writer of a non-NULL kind (the #501 clone copies its SOURCE's kind, so a clone of a `'data'` volume is `'data'`; every embedded/boot disk, VM-create-born volume, import, and template instantiation is NULL kind — no pre-#513 volume is affected), and it is the same discriminator the #522 delete's DP6 kind gate already rides — which cuts both ways, disclosed (review-folded): the discriminator cannot distinguish an ORIGINAL #513-created standalone volume (whose data sits at the carrier `{volume_id}.img`) from a CLONE target of one (whose data the stord local backend mints at `{source_id}-{clone_id}.img` — a pre-existing defect, no open path navigates that name, tracked as #540). For clone targets this fix and the #522 delete gate are equally wrong: the attach still create-on-opens a fresh empty file at `{clone_id}.img` and the delete reclaims that wrong file while the clone's real data leaks. The clean-reclaim guarantee below is scoped to ORIGINAL standalone volumes; no new signal was invented. **The fix (control-plane tiers only — the agent is untouched)**: `volume_attach_spec_json`, the one shared producer behind both the orchestrator's A8 dispatch and the BFF's A9 mutate leg, now takes the volume's kind beside its class and emits `"locator": "{volume_id}.img"` for standalone (`'data'`) volumes of every non-LVM class (NULL class = local: exactly the locator key, still never a materialized `"local"`); LVM standalone volumes keep the class-only payload because the agent's LVM default already shapes the carrier's `/dev/mapper/{vg}-{vid}` dm-path token (an explicit `.img` locator would be the wrong shape for that open). Embedded volumes (NULL kind — all pre-#513 lineage) keep the pre-#533 bytes byte-exactly: no locator key, the A4 bare-id default, A1's vm-dir-nested path untouched. The kind reaches the producer through the existing single-round-trip claim discipline: the orchestrator's two claim statements (accepted + retryable) resolve `volume_kind` beside `volume_storage_class`/`volume_capacity_bytes`, and the BFF mutate lookup (`VolumeLookupRow`) selects it beside the class. Every other path that references a standalone volume's file was verified agreeing on the carrier locator and is unchanged: the #513 create carrier and the #522 delete destroy (both carrier-shaped by construction), the agent's A2 re-attach loop (already the relative `{volume_id}.img`), resize/snapshot/restore/clone (stord calls by volume id — no locator), VM delete (stops at detach+close), and the core-managed runtime (the standalone volume RPCs fail closed there, the #378/#495 posture). **The #522 interaction is now clean end-to-end for original standalone volumes** (the #513-created population; clone targets remain on the pre-existing broken path, #540): deleting an attached-then-detached original standalone volume reclaims exactly one file — the attach open and the destroy name the same `{volume_id}.img` — pinned by a new agent-tier lifecycle test (create → attach → detach → delete through the real handlers against the recording mock stord: both opens and the destroy carry the carrier locator, no bare-id open anywhere in the event log). The full pin set, tier by tier: the producer's exact bytes (standalone NULL-class → `{"locator":"vol.img"}`, standalone LVM → class-only, standalone + non-LVM class → class AND locator, embedded → `{}`/class-only unchanged, a non-`'data'` kind → the embedded shape), the orchestrator dispatch's spec_json for the standalone/local, standalone/LVM, and embedded shapes plus the claim query's kind resolution, the BFF mutate accept path's payload at the same trait boundary production uses, the agent A4 parser threading the CP-produced standalone bytes to the stord open (never the bare id), and the no-regression pins for embedded disks — A1's vm-dir-nested locator and A2's relative re-attach locator, newly recorded by the reconcile-tier mock stord so a future locator change to either open site fails a test. **Non-scope, disclosed**: no sweep of stray files already minted for volumes attached before this fix — the field population is unknowable from the tree (every standalone attach since #513 minted one at the then-default bare-id locator), a sweep would hard-code the bug's artifact into a reclaim contract the #522 design explicitly kept narrow, and the destroy deliberately still never chases the bare-id path (the stord-backends pin that destroy does not widen is unchanged and still green); this fix stops NEW strays only. Residual, disclosed: the CP-shaped locator inherits the A4 seam's pre-existing trust posture — the agent's attach parser has never run `is_safe_id` on the volume id (the bare-id default carried the same traversal exposure, and the ids in play are CP-minted or clone-target rows); a safe-id guard at the A4 seam would be its own hardening decision. Rollback: revert restores the bare-id default — newly attached standalone volumes re-mint strays, but there is no data-loss risk (the carrier file is untouched either way) and nothing is corrupted. Design writeup (the DP2 locator guard and §8): [`docs/design/issue-513-volume-create-api.md`](docs/design/issue-513-volume-create-api.md); the delete-side interaction: [`docs/design/issue-522-volume-delete-api.md`](docs/design/issue-522-volume-delete-api.md) DP4. (#533)
- **BFF (`POST /v1/vms/import` unreachable — issue #496, CSRF middleware content-type gate)**: the multipart import route is reachable end-to-end. Since the CSRF middleware's introduction it rejected every non-`application/json` content type with 415 *before routing*, so the route's handler (real, handler-tier-tested, #386-stamped ownership) could never execute through the router — a multipart POST died in the middleware no matter what the client sent. The fix adds exactly one admissible shape beside JSON: a non-GET request with `Content-Type: multipart/form-data` **and a non-empty `x-csrf-token` header** passes the gate; multipart without the header is 403 `CSRF_REJECTED` before routing; every other content type (the form-native `application/x-www-form-urlencoded` and `text/plain`, and a missing one) keeps the exact pre-#496 415. **The enforcement shape, disclosed precisely**: the marker lives in the middleware (one enforcement point, no route exemptions, the body is never read — the multipart stream is left intact for the handler), and it is header-*presence*, not a cryptographically verified token — because the tree has no CSRF token issuance/verification to verify against (the `x-csrf-token` name existed only in the CORS allow-list; introducing a real token model is a broader redesign, explicitly non-scope). The security argument is that this extends the middleware's existing model rather than changing it: the posture was never shared-secret-based, it is "un-forgeable request shape" — `application/json` is admissible because a cross-site HTML form cannot produce that content type, and multipart needs its own marker because a form *can* produce it (`enctype="multipart/form-data"`); a custom request header is un-producible by forms (they cannot set headers at all) and by `fetch()` without a successful CORS preflight, so a cross-site attacker is blocked at the same layer as the JSON path. SameSite=Strict on the `chv_session` cookie remains the primary cookie defense, unchanged. **No content-type lie evades the check**: claiming multipart without the header is 403 on every route before any handler; claiming multipart with the header against a JSON route still dies in the handler's `Json` extractor (415, zero journaling) — and on the body-less handlers (e.g. the backup-job delete/toggle routes) a multipart+header request does reach the handler, but only after satisfying the same un-forgeable header marker the JSON path sets, so the attacker set able to drive a state change is byte-identical before/after (the `Json` extractor's 415 was never the load-bearing bar — the un-forgeable shape was); claiming `application/json` against the import route still dies in the handler's `Multipart` extractor (400 `InvalidBoundary`, zero journaling) — and JSON was already an un-forgeable shape, so that claim is not a weakening. New security tests (`crates/chv-webui-bff/tests/csrf_multipart_import.rs`, all through the real `bff_router`) pin the four facts: end-to-end reachability (multipart + header → 200 with journaled vm/volume/operation rows), CSRF enforcement on the multipart path (no header, or a blank one → 403 `CSRF_REJECTED` with zero journaling, **with a fully valid operator JWT** so the rejection is provably the CSRF layer and not auth), the JSON path unchanged (a JSON POST still passes the gate and is stopped by auth, not CSRF; form-native and missing content types still 415 — the CSRF header does not buy them through), and the content-type-lie probes in both directions. The `volume_creation_ownership.rs` import test keeps its direct handler invocation (its NOTE is updated: what it tests is handler-tier ownership journaling; the router-driven path is now pinned by the new suite), and the import handler itself is untouched — the defect was purely middleware-tier. Comment-only updates keep the three places that document the CSRF posture accurate (`auth.rs`'s cookie-fallback note, `handlers/auth.rs::login`, and the control-plane router's legacy backup-route note — the same middleware function is mounted there, so its JSON routes inherit the gate unchanged; it has no multipart route). Non-scope, unchanged: the historical ownerless-volume backfill decision folded into #496 (maintainer decision pending) and any broader CSRF redesign. Residual risk: the multipart path's marker is un-forgeability-of-shape (header presence), consistent with the JSON path's content-type marker — not proof of token possession; a full token-issuance model would be strictly stronger and remains a separate, deliberate design decision. (#496)
- **Agent (nwd respawn config fidelity — issue #504, the #385 defect class for the network daemon)**: the agent supervisor's respawn of a dead nwd no longer silently discards the operator's `nwd.toml` keys. The generated respawn config carried only `socket_path`, `runtime_dir` (the **agent's** dir, not the operator's), and a hardcoded `log_level`: everything else the operator configured was dropped on respawn, including the `[overlay]` block (VXLAN MAC-learning/ARP-suppression/inner-MTU posture), the `[ebpf]` block (program path and default action — a `default_action = "allow"` deployment respawned as `deny`), the `[fabric]` block (a stretched-L2 fabric node respawned with the provider disabled, fabric RPCs failing closed), `metrics_bind`, and the operator's `log_level`/`runtime_dir`. Latent today because those blocks are optional with behavior-preserving defaults; live the moment an operator relies on any non-default nwd setting and nwd crashes. Fix, opt-in and mirroring #385's landed stord mechanism exactly: new `AgentConfig.nwd_config_path` (`Option<PathBuf>`, default `None` = today's generated-config behavior byte-exactly). When set, the supervisor execs `chv-nwd <operator-config-path>` directly — no config generated, every operator key (and every future key) survives respawn by construction; the supervisor validates only that the file is readable, parses as an `NwdConfig`, and its `socket_path` matches the agent's `nwd_socket`. On ANY validation failure (missing file, parse error, socket mismatch — the mismatch fallback is mandatory: an nwd bound elsewhere would wedge the agent's health check forever) it emits a loud warn naming the reason and takes today's generated-config path unchanged, so validation failures are never worse than status quo. As disclosed for #385, the fallback is validation-scoped: a config that *validates* but fails at daemon startup (an unwritable `runtime_dir`, a `[fabric]` provider that cannot initialize) crash-loops on the operator path under the supervisor's restart throttle and never falls back — the same posture as systemd `Restart=on-failure` restarting the same broken file, same remedy (fix the operator config); the health check is never wedged. The health check, lifecycle, and the entire #385 stord path are untouched: the spawn side of the mechanism was already shared (`start_daemon`'s `config_path` parameter, landed with #385), and the nwd validation is a deliberate parallel implementation (`validate_passthrough_nwd_config`) rather than a shared generic helper — a loader-closure/trait abstraction would rewire the pinned stord validation for no behavioral gain, while the only duplicated body is the handful of socket-compare lines; the stord path's behavior is byte-identical (its full #385 test suite passes unchanged). `install.sh` sets `nwd_config_path` for standard installs (it writes `/etc/chv/nwd.toml` itself with a matching socket, `root:chv 0640` — agent-readable without an extra group grant); hand-managed deployments set the key per `docs/examples/agent.toml`, `docs/DEPLOYMENT.md`, and `docs/OPERATIONS.md`. Security posture unchanged: `nwd.toml` was always an operator-controlled, root-owned file, and the pass-through is the same trust boundary as systemd's existing `ExecStart=/usr/bin/chv-nwd /etc/chv/nwd.toml` — the agent merely takes over systemd's role for the crash window. (#504)
- **BFF (quota enforcement gap — issue #525, the #524 review's maintainer-dispositioned follow-up)**: standalone volumes now accrue toward the aggregate storage quota. `enforce_user_quota`'s storage-usage SUM joined `volumes → volume_desired_state → vm_desired_state` via `attached_vm_id`/`requested_by`, so a standalone volume (NULL `attached_vm_id` — the only kind `POST /v1/volumes/create` makes) never joined and never accrued toward `used`: each create was individually checked against `max_storage_bytes`, but N successive creates could stack arbitrarily past the aggregate limit (the #513 design's DP6 had assumed the SUM would capture them automatically). Both quota usage meters (`quotas.rs::compute_usage_payload` behind `/v1/usage` and `/v1/quotas/:user_id/usage`, and `quotas.rs::check_quota` behind `/v1/quotas/check`) under-reported standalone volumes the same way, so display disagreed with what little enforcement saw. The fix is one canonical query, `quotas.rs::storage_usage_bytes`, read by all three sites so enforcement and display agree byte-for-byte, with the adopted counting rule: **a volume accrues toward user U's storage usage iff U owns it (`volumes.owner_id = U`) OR it is attached to a VM U requested** — the pre-existing attach-join semantics, plus ownership, in a single pass with no double-counting (the joins are 1:1 from `volumes`, both join keys primary, so a volume U both owns and attached to U's own VM sums once) and a pinned cross-user rule (a volume owned by A attached to B's VM accrues once to A, the owner whose create consumed the capacity, and once to B, the requester whose VM footprint carries it — independent quota claims; a pre-#386 ownerless volume keeps accruing only via attachment, exactly as before). **Behavior change, disclosed**: a quota'd user at (or near) their storage limit can now be refused a standalone volume create — or a VM create, resize, or template create — they would previously have been granted; that is the fix working, not a regression, and no quota limit or 422 semantics changed, only the `used` computation. The same meter queries also had a row-fan-out shape (LEFT-JOINing the volume tables into the per-VM cpu/memory sum multiplied a VM's `cpu_count`/`memory_bytes` once per attached volume, so a two-volume VM showed double its CPU); storage now computes in its own query and the per-VM sums run over `vm_desired_state` alone, fixing both directions at once. New tests (`crates/chv-webui-bff/tests/volume_quota_standalone.rs`): the #525 stacking sketch (create at the limit → second create → 422 with zero journaling), the no-double-count rule, the cross-user rule (enforcement and meters for both users), and the meters-include-standalone-bytes assertions for all three read paths; `quotas_usage_authz.rs` gains the fan-out pin (a two-volume VM's CPU counts once). Landed before #513 PR 3/4 advertise `volume create` to tenants, per the issue's timing constraint. (#525)
- **Docs (OPERATIONS.md + DR runbooks — issue #372, PR 3 review round)**: corrected broken API examples and command-table drift in the operator docs touched by the dead-group removal. `docs/OPERATIONS.md`'s command table is fully realigned with the real binary: phantom `show` spellings replaced with the real subcommands (`vm/node get`, `image list/import/delete`, `volume list/snapshot/clone`, `network list/create/delete`, `task list/watch`), the real `vm migrate`, `migrate list`, and `health check/report/cluster` entries added, and the resize example's nonexistent `--memory-mb` flag replaced with the real `--memory "8G"`. The DR runbooks' backup API examples now match the real handler shapes: `GET /v1/backups/schedules` returns `.items[]` with `enabled` (not `.schedules[]` with `status`), `GET /v1/backups/jobs` returns `.items[]` with `target_path` and does not server-side filter by `vm_id` or `status` (the runbooks now filter client-side with jq `select`), and the field the SQLite queries call `destination` is named `target_path` in API responses (both columns exist in the store; the note says so). The full-site-recovery runbook's "Backup Worker Verification" step no longer calls the never-registered `POST /v1/backups/run` — it uses the real `POST /v1/backups/jobs` + `POST /v1/backups/jobs/:job_id/execute` pair and states plainly that execution is currently a guaranteed-fail no-op ("Backup is not DR"): the check verifies the job lifecycle is journaled and observable, not that a backup succeeds. The old examples were false negatives waiting for the worst moment — a `jq` over a nonexistent key prints nothing whether or not the data exists. (#372)
- **chvctl (live-path contract fixes — issue #372, PR 2 of the adopted decomposition)**: the fixable live drift the #372 harness pinned is fixed, flipping the pinned harness rows green (45 rows total now pass; the `storage`/`migrate`/`backup` 404 pins stay red-pinned for the PR 3 removals, untouched). **`user delete` (DP2)**: the positional arg is now `user_id` (body `{"user_id": ...}`) instead of `username`, which the BFF's delete handler rejected with 400 `missing user_id` on every invocation — the command had never worked, so there is no compat surface to break; `user list` now includes the `user_id` column so the key is discoverable, and the harness row asserts the delete end-to-end (seed, delete by id, gone from the list). **`task watch` (DP6)**: the command now polls the new `POST /v1/tasks/get` instead of the list route (whose handler silently ignored the `task_id` key, leaving the loop printing `Status: unknown` forever), matches the REAL status vocabulary — capitalized `Succeeded`/`Failed`/`Cancelled`/`Rejected`/`Stale`/`Conflict` (`OperationStatus`), never the old lowercase `completed` — exiting 0 on `Succeeded` and non-zero on every other terminal status, and is bounded by a new `--timeout <seconds>` flag (default 900 = 15 min) so a stuck task can no longer hang the CLI (the exit-semantics behavior change is disclosed under Changed above). **Display columns (DP10)**: the four `list` commands no longer print phantom columns the BFF never served (which rendered as silent empty cells) — `task list` drops `type`/`created_at` for the real `operation`/`started_unix_ms`, `network list` drops `cidr`/`vlan`/`status` for the real `scope`/`health`/`exposure`/`ipam_mode`/`is_default`, `volume list` replaces `attached_to` with the real `attached_vm_id`/`attached_vm_name`, and `image list` drops `format`; the harness rows flipped from column-absence pins to column-presence assertions on the corrected sets. **`network create --vlan` removed (DP7)**: see the Removed entry above for the full disclosure. **`image import` (DP10)**: the redundant dual-key send is dropped — chvctl sends only `source_url` (the BFF's `url` back-compat alias stays server-side for older builds). The CLI spec (`docs/specs/ops/chvctl-cli-spec.md`) is realigned with the real binary in the same PR: the nonexistent commands it documented (`volume show/create/delete`, `image show`, `network show`, `task show`, `backup show/create/restore`) are removed, the wrong spellings corrected (`vm get`/`node get` not `show`, `vm resize --memory` not `--memory-mb`, the real `vm create` flag set, `storage list/show/create/delete` not `list-pools`/`show-pool`), the credentials path corrected (`~/.config/chvctl/credentials`, not `~/.chv/`), the short-flag column dropped (the binary defines none), and the known-broken groups are listed as pending removal. Design writeup (§5.1, adopted 2026-10-06): [`docs/design/issue-372-chvctl-bff-contract-drift.md`](docs/design/issue-372-chvctl-bff-contract-drift.md). (#372)
- **BFF (VM-create storage-class capability check — issue #379, follow-up to #512's post-merge second pass)**: the #379 DP4 accept-time node-capability check is now real on the production create surface. #512 wired `ensure_node_offers_storage_class` into the lifecycle service's `create_vm` gRPC RPC, which has no production caller — the only production create surface is the BFF's `POST /v1/vms`, which persists `vms`/`vm_desired_state`/`volumes`/`volume_desired_state`/`operations` rows directly, so a create requesting a class the node does not offer (or a classless disk — NULL = local — on an LVM-only node) was accepted with 200 and failed only at the agent/stord open (fail-closed and safe, but the create-side 400-before-journaling that the #512 entry and `docs/OPERATIONS.md` describe was not realizable on that path; the attach-side check was already correctly reachable). The fetch + decide + rejection-message composition now lives in ONE place, `NodeRepository::node_storage_class_rejection` (`chv-controlplane-store` — the crate below both surfaces, beside the `get_storage_classes` reader it builds on and the shared `chv-hypervisor-api` predicate), and both accept-time callers use that single implementation: the lifecycle RPC's `ensure_node_offers_storage_class` (unchanged behavior — now a thin mapping of the shared rejection to `InvalidArgument`; its tests and `vm_spec_disk_classes` remain as RPC-surface coverage for the multi-disk agent-spec shapes the BFF payload cannot express) and the BFF create handler, which checks the create's disk class against the placement node's advertised `node_inventory.storage_classes` immediately after the existing `storage_class` vocabulary validation and BEFORE the create transaction — a rejection journals nothing, the same ordering discipline as the unknown-vocabulary 400 and the attach-side path. Fail-open preserved byte-exactly: a node that never reported classes (no inventory row, or an empty list) keeps accepting any class — an unreported node never rejects, and stord's backend validation at the open remains the backstop; a `node_id` that does not parse as a domain `NodeId` skips the check rather than introducing a new rejection mode. Classless-on-local and local-only creates are unchanged. New BFF-tier tests pin: offered class → 200; unoffered class → 400 with zero journaled rows; classless on an LVM-only node → 400; classless on a local node → 200; unreported/empty classes → 200 (fail-open); a legacy `localdisk` report normalizing so a classless create still accepts. (#379)
- **Release tooling (nightly release asset pruning — issue #508)**: the rolling `nightly` pre-release no longer accumulates assets up to GitHub's 1000-asset cap. The cap was hit on 2026-10-05 (166 build-groups across 8 days — `package-nightly.yml` publishes ~6 assets on every push to main and never pruned), after which every nightly publish failed; a one-time manual prune (916 assets deleted down to the same 14-build retention) unblocked the release, and this change makes the retention durable in the workflow. `package-nightly.yml`'s publish job now prunes the release's assets BEFORE its upload step: assets are grouped by the `nightly.YYYYMMDD.g<sha>` build identifier every asset of one run shares (retention is by build group, not calendar night — the workflow runs multiple times per day), the 14 groups with the newest asset `created_at` timestamps are kept, and everything else is deleted, including undated per-run stragglers (a stale `SHA256SUMS`, an old-version `chvctl_0.0.1_amd64.deb`) that the workflow re-creates on every run. The prune is a no-op while the release is under the retention target, is idempotent, never touches the same run's assets (it runs pre-upload; the existing delete-before-upload of `SHA256SUMS` is unaffected), and is fail-soft by decision: a prune hiccup (release lookup, asset listing, or an individual delete) logs a `::warning` with the affected count and the publish proceeds — retention housekeeping must not block artifact publishing, and the next run prunes again. A summary line (groups found/kept/deleted, assets before/deleted/remaining, delete failures) lands in every run's job log. (#508)
- **Packaging (.deb/.rpm postinst — #385 follow-up, install-surface parity)**: the package postinstall now grants the agent service user membership in the `chv-stord` group, closing the parity gap between the two standard install surfaces. #506 made `stord_config_path = "/etc/chv/stord.toml"` part of the packaged `/etc/chv/agent.toml` (the .deb's config source), and `install.sh` grants the agent user group-read of a hardened `stord.toml` (`root:chv-stord 0640`) — but the postinst never ran the equivalent `usermod`, and the packaged `stord.toml` ships 0644 root:root, so a .deb operator applying the documented hardening made the file unreadable by the agent: every stord respawn would silently degrade to the generated config (warn-only fallback), and the docs' "the standard install grants this via the chv-stord group" was untrue for package installs. The postinst grant is idempotent (per-entry membership guard, matching the #325 convention) and applies at the agent's next (re)start — systemd merges the user's NSS groups into the unit's `SupplementaryGroups`; the postinst deliberately still does not restart services (matching the preremove upgrade contract), and respawns before that next start already fall back safely with the loud warn. `install.sh` and the pre-hardening .deb behavior are unchanged. The M4.2 clean-install qualification harness now asserts the membership (`assert_group_member chv-stord chv`). (#385)
- **Control plane (docs — issue #384 follow-up)**: re-anchored the #384 design doc's writer-census line refs at the #501 merge commit (that merge's own insertions had shifted them; the clone-path rows now cite the as-built `materialize_clone_target` locations), and corrected this section's #384 entry: the vtep fabric-IP 409 reclassification surfaces through `enroll_node` and `report_node_inventory` only — fabric-plan compile flattens its errors to `Internal` regardless of class. Documentation only; no code change. (#384)
- **Agent (stord respawn config fidelity — issue #385)**: the agent supervisor's respawn of a dead stord no longer silently discards the operator's `stord.toml` keys. The generated respawn config carried only `socket_path`, `runtime_dir` (the **agent's** dir, not the operator's), a hardcoded `log_level`, and — since #377 — `path_allowlist`: everything else the operator configured was dropped on respawn, including `backend_type` (an LVM/iscsi/ceph deployment respawned as the `local` backend — a daemon that reports healthy on the socket while serving the wrong backend and data location), `device_allowlist` (fail-open to allow-all device paths), `backend_allowlist`, `migration_dest_allowlist`, and the `[migration]` block (inbound receiver listener silently disappears), plus the recorded `stord.db`/snapshot `runtime_dir` relocation trap. Fix, opt-in: new `AgentConfig.stord_config_path` (`Option<PathBuf>`, default `None` = today's generated-config behavior byte-exactly). When set, the supervisor execs `chv-stord <operator-config-path>` directly — no config generated, every operator key (and every future key) survives respawn by construction; the supervisor validates only that the file is readable, parses as a `StordConfig`, and its `socket_path` matches the agent's `stord_socket`. On ANY validation failure (missing file, parse error, socket mismatch — the mismatch fallback is mandatory: a stord bound elsewhere would wedge the agent's health check forever) it emits a loud warn naming the reason and takes today's generated-config path unchanged, so validation failures are never worse than status quo. A config that *validates* but fails at daemon startup (a missing/unwritable `runtime_dir` parent — stord aborts opening its session store; a bad backend constructor; migration TLS material checked at startup, not parse time) is a different case, disclosed in `docs/OPERATIONS.md`: the supervisor re-validates the file (it still passes), re-execs the operator path under its restart throttle, and never falls back to the generated config — the same posture as systemd `Restart=on-failure` restarting the same broken file, with the same remedy (fix the operator config); the health check is never wedged. The health check and the rest of the supervisor lifecycle are untouched, and the nwd spawn path is deliberately unchanged (tracked as #504). `install.sh` now sets `stord_config_path` for standard installs (it writes `/etc/chv/stord.toml` itself with a matching socket and grants the agent user group-read via the `chv-stord` group); hand-managed deployments set the key per `docs/examples/agent.toml` and `docs/OPERATIONS.md`. Security posture unchanged: `stord.toml` was always an operator-controlled, root-owned file (`root:chv-stord 0640`), and the pass-through is the same trust boundary as systemd's existing `ExecStart=/usr/bin/chv-stord /etc/chv/stord.toml` — the agent merely takes over systemd's role for the crash window (does not weaken #376/#377; the supervisor reads the file using the install-time group read grant). Design writeup: [`docs/design/issue-385-stord-respawn-config-fidelity.md`](docs/design/issue-385-stord-respawn-config-fidelity.md) §6.1. (#385)
- **Control plane (clone target TOCTOU — issue #384)**: `clone_volume`'s target materialization no longer races. The accept-time target-absence check and the target write used to be two separate steps around the general `upsert_volume` (`ON CONFLICT DO UPDATE` — the physical `volumes` row has no generation guard): two concurrent clones onto the same caller-supplied target id (the only volume-id class with no randomness protecting it — the BFF forwards the request body's `target_volume_id`, and the BFF's per-request idempotency keys do not dedupe concurrent clones) could both pass the check, both journal and accept operations, and both dispatch to the agent, with the physical row last-writer-wins and two live conflicting operations on one target; separately, a resize of the clone SOURCE committing between the shaping read and the write silently gave the target a stale capacity. The store now has `materialize_clone_target`: one `BEGIN IMMEDIATE` transaction that reads the source row under the write lock (the read can no longer split from the target write — closing the clone's exposure to the resize executor's direct `UPDATE volumes SET capacity_bytes`, the only unguarded physical-table writer), strictly inserts the target (`ON CONFLICT DO NOTHING` + rows-affected, so a concurrent same-target materialization fails closed instead of overwriting the winner's shape), and writes the generation-guarded `volume_desired_state` intent row in the same transaction. **Error contract, disclosed**: the race loser gets the Conflict class — gRPC `ALREADY_EXISTS`, HTTP 409 through the BFF's already-mapped `Conflict → BffError::Conflict` arm (the store→service `From` mapping for `StoreError::Conflict` is new) — while the accept-time pre-check keeps its `InvalidArgument`/400 "target volume id already exists"; the two paths are now distinguishable in logs, and the race loser's journaled operation is marked `Failed/INTENT_PERSISTENCE_FAILED` instead of being left Accepted. The new `StoreError::Conflict` arm is not clone-scoped, disclosed: the pre-existing vtep fabric-IP conflict (a registration losing repeated races in the `100.100.0.0/16` pool, `store/vtep.rs`) now also surfaces as `ALREADY_EXISTS`/409 instead of the old `Internal`/500 across `enroll_node` and `report_node_inventory` (the only production paths that surface the vtep conflict — fabric-plan compile flattens its errors to `Internal` regardless of class) — a classification improvement (a well-formed, retry-able report no longer renders as a server fault), disclosed here. **Idempotent replay, disclosed**: a direct gRPC caller repeating `meta.operation_id` re-runs the intent persist (the BFF and chvctl never set one), which with a strict insert would collide with its own earlier materialization — the operation receipt now carries a `created` flag (`create_or_get`'s insert rows-affected), and a replay whose existing target row matches this operation's shape is an idempotent success (same operation id acked, no row rewritten, nothing re-dispatched); a replay-eligible request skips the target-absence pre-check (on replay the target legitimately exists — this operation materialized it), so a first-time request carrying an `operation_id` against an existing target now gets 409 with a journaled Failed op instead of the pre-check's 400 with no residue — every existing client sends an empty `operation_id` and keeps the 400 path unchanged. Residual, disclosed: replaying a Conflict-failed operation with the same caller-supplied `operation_id` re-runs `accept_operation` — the #378 §7 terminal-replay quirk (a `Failed` journal row is resurrected to `Accepted` and re-dispatched), newly reachable for the clone residue; see the design doc's residual risks (§8). The general physical-row generation guard (the issue's broader finding) is deliberately deferred by maintainer decision with named reopen triggers (a new direct physical-table writer; a writer decoupling from the desired-state transaction; demonstrated physical-row corruption) — design writeup: [`docs/design/issue-384-physical-table-generation-guard.md`](docs/design/issue-384-physical-table-generation-guard.md) §6.1. No other writer changed: `upsert_volume`, the agent fragment-reconcile path, and the resize executor are untouched. (#384)
- **Control plane (overlay fan-out fast-fail — second-pass review of #500, issue #378 §7 follow-up)**: documentation and ordering hygiene on the merged all-refusals fan-out path, no behavior change. The `OverlayManager` type doc still described the pre-#500 contract ("individual node failures … do not fail the overall operation") and so actively contradicted the merged terminal path; it now states the real contract (mixed per-node failures aggregate as `Internal` and stay on the shared retry curve, corrected by the next plan dispatch; an all-`Unimplemented` fan-out — including the partial-success shape where some nodes applied their plan and only the failing nodes refused — fails terminally `Failed`/`UNSUPPORTED_BY_AGENT` on the first dispatch, no re-dispatch). The all-refusals roll-up message no longer reads as "all participants refused" in that partial-success shape — it now says "refused by all N failing node(s)" (nothing grepped the old wording: no test, orchestrator assertion, or qualification script matches it — the orchestrator tests assert on the agents' own refusal text, which rides the message verbatim either way). And the "deterministic fan-out order" claim behind the roll-up is now formally true instead of relying on SQLite's unordered scan: `get_fabric_peers_for_network` gained `ORDER BY node_id` (matching the store's house ordering for node lists), pinning the fabric-plan compile order and therefore the roll-up output; a new store test seeds peers in non-sorted registration order and asserts the flood list comes back in `node_id` order. (#378)
- **Control plane (Unimplemented fast-fail — overlay fan-out leg, follow-up to #498 / issue #378 §7)**: the `UpdateOverlay` fabric fan-out now preserves the `Unimplemented` identity when every per-node failure is a refusal, closing the one surface #498's fast-fail did not actually cover despite its "applies to every Unimplemented dispatch" disclosure. `OverlayManager::send_fabric_update` aggregated all per-node dispatch failures into a fresh `Internal`, erasing the refusal identity before the tick handler could classify it, and `dispatch_update_overlay` had no error arm writing terminal rows — so an `UpdateOverlay` against an all-core-managed cluster (every node's agent answering `UNIMPLEMENTED` with "update_overlay is unsupported in core-managed mode") still ran the full 10/20/40 s retry curve to an opaque `Failed/DISPATCH_FAILED` (~70 s of noise for an operation that could never succeed). Now: when the fan-out's failures are ALL `Unimplemented` refusals, the aggregation returns one `Unimplemented` carrying the deterministic per-node roll-up (fan-out order), and `dispatch_update_overlay` gained the terminal-write arm mirroring the single-node dispatch path — `Failed` / `UNSUPPORTED_BY_AGENT` with the agents' refusal text on the FIRST dispatch, zero retries, no `mark_for_retry` resurrection, and the same flatten-to-`Internal` convention if the terminal write itself fails. Mixed fan-out failures (some refusals, some other error classes) are deliberately unchanged: they keep today's `Internal` aggregation and retry curve, because a partial refusal is not terminal-class for the operation — the non-refusing nodes may succeed on retry. The #498 CHANGELOG disclosure's blanket claim is now accurate. Design doc §7/§12 status markers corrected and the as-built record extended; the volume-restore runbook's Path A now notes the core-managed accept-time 400. (#378)
- **Control plane / agent (zombie VMs — issue #368)**: a VM create whose Core effect terminally failed on the agent (e.g. a transient stord/nwd backend failure during the create) left the VM desired-but-never-created forever — the dispatch had already acked ok, so the convergence loop never revisited it, and the CP UI showed the desired power state as if the VM existed. Fixed with four coordinated pieces and no proto change. **C1 (Core re-drive primitive)**: the Core store gains `requeue_failed_create` — a CAS on the live `vms` row requiring the VM's latest create operation to be terminally `failed`, which derives a canonical create envelope from the live row and inserts a NEW `CreateVm`-kind operation so the existing effector simply re-executes it (failed operations stay terminal: a re-drive is always a new operation, never a resurrection; VM ids are never reused across specs; every journal mutation stays inside the executor's single-writer claim path), plus a claim-time fence: a requeued create claimed against a tombstoned (operator-deleted) VM persists terminal `Failed` with code `VM_TOMBSTONED` in the same transaction and never runs. **P1 (agent telemetry)**: the agent's existing `VmStateReport` loop reports terminally-failed creates as `runtime_status = 'Failed'` carrying the public-safe Core failure code. **P2 (CP re-drive loop)**: the orchestrator tick runs a bounded re-drive pass gated on the desired state still demanding the VM (an operator delete stops the loop) and on no incomplete create-family operation in flight (a crashed re-drive holds the gate closed until restart classification resolves it as `InspectRequired`), re-issuing the create as a new `RecreateVm` operation at the original create's generation, spaced by the existing dispatch-retry backoff curve (10 s / 20 s / 40 s, at most 3 attempts, no new config knobs). **P3 (visible failure)**: on exhaustion the VM is marked terminally `Failed` with `CREATE_REDRIVE_EXHAUSTED` plus the reported failure code, and the BFF now renders a `Failed` runtime status as-is instead of the desired power state, surfacing `last_error` — never a silent zombie. Behavior for VMs that never hit a terminally-failed create is unchanged. Residue idempotency of the re-executed create is pinned at the mock runtime tier and against the local stord backend (re-open with the same provisioning hints does not re-seed/resize; re-attach is idempotent); the ceph/iscsi/lvm backends carry the same idempotent open/attach contract but are not separately pinned. Design writeup: [`docs/design/issue-368-journaled-create-redrive.md`](docs/design/issue-368-journaled-create-redrive.md). (#368)
- **Storage (stord, startup log — second-pass review of #483)**: the disabled-migration startup confirmation line is restored to the daemon wiring, and now fires exactly once. #483's extraction of the startup wiring into `load_migration_materials` dropped `main`'s `else` branch that logged `storage migration is disabled: migration actions will be unavailable` for `migration.enabled = false`. The loader (`load_migration_tls` in `chv-stord-core`) still emitted its own copy of that line — it had since #252, so before #483 a disabled stord actually logged the line *twice* — but the daemon-level confirmation belonged to the wiring, and its loss was flagged in review. The line now lives in `load_migration_materials` (so it is pinned by unit tests at the wiring seam, like the rest of the wiring sequence) with the cause spelled out — `storage migration is disabled (migration.enabled = false): migration actions will be unavailable` — and the loader's duplicate emission is removed, so a disabled stord logs the line exactly once. The three enabled shapes (source-only, destination-only, both) are unchanged: they never log the disabled line, and their own startup lines (the loader's "storage migration client identity not configured" for destination-only, `main`'s "storage migration mTLS enabled" / "storage migration receiver mTLS material validated") are untouched. New unit tests in `cmd/chv-stord` pin all four shapes, including the exactly-once property.
- **BFF (volume ownership — issue #386)**: volumes created by VM import (`POST /v1/vms/import`) and VM-template instantiation (`POST /v1/vm-templates/:id/clone`) are now stamped with the creating operator (`volumes.owner_id = claims.sub`), mirroring `vm create` (`vms.rs`). Both routes are `require_operator_or_admin`, but the two INSERTs previously left `owner_id` NULL — and `require_volume_owner` rejects ownerless volumes for non-admins ("resource has no owner; admin access required") — so the operator who imported a VM or instantiated a template could not attach, snapshot, resize, or restore the volume they had just created; it was admin-only from birth. Same functional class as the clone-target ownerlessness fixed in the #381 follow-up. Ownership only tightens: no authz, role, or mTLS behavior changed — a different operator is still forbidden on the new rows, admins still bypass the owner check, and the control-plane upsert's COALESCE still never strips an owner. New integration tests (`crates/chv-webui-bff/tests/volume_creation_ownership.rs`) pin all four facts and fail against the pre-fix INSERTs. Residual: volumes created by these two paths **before** this fix remain ownerless (admin-only); see the PR for the attribution analysis and the proposed — not implemented — backfill. (#386)
- **Agent (serial console persistence — issue #476)**: the `console.log` file sink is now lossless under console-output floods. The writer task was fed from the same capacity-4096 lossy broadcast as the WebSocket live view, and its `Lagged → continue` branch silently skipped the missed messages: under CH v53.0's post-reboot serial backlog replay (byte-at-a-time delivery — 45,699 of 45,736 live messages were 1 byte in the observed run) a writer parked mid-`write_all` could fall more than 4096 messages behind the drain thread and drop bytes from the durable record while WS and scrollback stayed byte-complete (a code-path finding from the #475 live recheck, now deterministically reproduced: a flood of 4,608 one-byte fan-out messages left console.log holding only the flood's 4,096-byte tail — the head of the stream, where the kernel banner lives, was skipped). The three console sinks are now bundled in one `ConsoleFanout` type — the lossless console.log feed (an unbounded mpsc whose receiver exists before any producer can send, which also eliminates the writer's old subscribe-time loss window), the unchanged lossy live-view broadcast, and the synchronously-appended scrollback — so every producer (the serial drain loop, the abandoned-connection drain, the shutdown drain) feeds all three sinks or none; the fan-out's `send` stays await-free, preserving the #469/#471 drain-continuously reader's no-park property against the #8322 backlog-flush truncation. The WS live view deliberately keeps its skip-and-resume semantics for slow clients (recovery is reconnect + scrollback replay, and pinning per-client agent memory would be worse), but a lag is now logged with the skipped count instead of passing silently. The 10 MiB console.log wraparound cap, the 256 KiB scrollback cap, the reboot rotation, the heal gates/budget, and the boot watchdog are unchanged. (#476)
- **Storage (stord, migration mTLS observability — issue #402)**: TLS-layer migration rejections were indistinguishable sender-side and invisible receiver-side. Sender: every TLS-layer rejection — wrong CA (`UnknownIssuer`), wrong server name (`CertNotValidForName`), expired destination certificate (`Expired`) — collapsed to the single text `failed to connect to peer with mTLS: transport error`, so an operator could not tell a misconfigured CA from a wrong server name without a debugger. The sender now walks the tonic error's source chain (the technique the loopback mTLS tests already used) and surfaces the terminal rustls alert/reason in the failure message and the migration task's `error_message` (e.g. `failed to connect to peer with mTLS: transport error: invalid peer certificate: UnknownIssuer`). Receiver: a peer rejected at the TLS handshake (untrusted client CA, no client certificate) produced **no log line at all** on the destination stord — tonic completes TLS handshakes inside its hyper accept path and drops transport-level failures with at most a debug-level line carrying no peer address. The migration receiver now completes the handshake in its own accept loop before handing the connection to the tonic server, so a rejected handshake never becomes a connection and is logged at warn level with the peer address and the alert/reason — `rejected migration TLS handshake peer=127.0.0.1:54962 reason=peer sent no certificates` / `reason=invalid peer certificate: UnknownIssuer` (and, when the *sender* aborts, `reason=received fatal alert: UnknownCA`). Both changes are quality-of-failure only: everything already failed closed, and still does — the rustls `ServerConfig` is built with the same mandatory `WebPkiClientVerifier` (no `allow_unauthenticated()`, no client-auth-optional, `h2` ALPN) that tonic's `ServerTlsConfig` built internally, and the sender still refuses to run without mTLS. Surfaced text is content-free by construction: alert/reason names only, never certificate contents or key material (pinned by the new tests). (#402)
- **Release tooling (`scripts/bump-version.sh` — follow-up to the 0.3.0 release cut, PR #473)**: version bumps now escape sed BRE metacharacters before interpolating the old version into rewrite patterns. The script built its sed commands as `s/${OLD_VERSION}/${NEW_VERSION}/g`, so with `OLD_VERSION=0.2.0` the pattern was the regex `0.2.0` — whose dots match any character — and it matched `0.200` inside the bridge CIDR `10.200.0.1/24`, corrupting six lines across `docs/DEPLOYMENT.md` and `scripts/install.sh` during the 0.3.0 cut, including the installer's runtime `INSTALL_CHV_BRIDGE_CIDR` default (`10.200.0.1/24` → `10.3.0.0.1/24`; PR #473 repaired all six by hand and flagged the script as this follow-up). Every sed call site that interpolates a version now matches it literally via an `escape_sed_pattern` helper: the five global replaces (README, DEPLOYMENT, install.sh, hosting files), the anchored Cargo.toml rewrite, the UI `package.json`/`package-lock.json` sed fallback, and the sidebar label — while the other release scripts (`version.sh`, `build-packages.sh`, `build-release.sh`, `scripts/release/*`) were audited and interpolate no version into any sed regex. Replacement behavior is otherwise unchanged: `v0.2.0`, `chv-v0.2.0-alpha`, `Version: 0.2.0`, and `version = "0.2.0"` references all still bump, with no word-boundary anchoring added. A new self-contained regression smoke test (`scripts/smoke-bump-version.sh`, wired into CI beside `smoke-version.sh`) runs the real script against a fixture containing genuine version refs plus CIDR trap lines and asserts the refs bump while the traps stay byte-identical — it fails against the pre-fix script with the exact observed corruption. Known residual, unchanged by design: a CIDR or other string that *literally contains* the version substring (e.g. a future bridge CIDR `10.3.0.1/24` at version `0.3.0`) is still rewritten by the intentional global replace; preventing that would require context-aware matching that breaks the embedded-ref contract. (#474)

- **Control plane (admin route registration — issue #372, found by the PR 4 contract row)**: `POST /admin/migrations/{id}/cancel` was registered with `{id}` brace path-param syntax, which axum 0.7's router (matchit 0.7.3) does not support — only `:param`. The route therefore registered a **literal** `{id}` segment and could never match any request: every real invocation fell through to the CP's NOT_IMPLEMENTED fallback with a 404, and no test ever drove the route, so the drift survived since its introduction (the server-side twin of exactly the failure class #372 documents on the CLI side). The registration is now `:id`; the route's advertised path, admin tier, handler, and semantics are unchanged — this only makes the route resolvable, which the `migrate cancel` contract-harness row now proves end-to-end (a seeded non-terminal migration's cooperative-cancel flag is asserted to actually land). The repointed `chvctl migrate cancel` consumes this route (#372 DP4). **Sibling routes with the same latent bug — `/admin/nodes/{id}` and `/admin/operations/{id}` — are fixed the same way in this PR's review round** (maintainer-approved fold): both registered literal `{id}` segments and could never match, so every real id fell through to the NOT_IMPLEMENTED fallback with a 404 indistinguishable from a missing id — admin-tier and fail-closed, with zero consumers in the repo, so no correctness or security exposure, just two more registered-but-dead surfaces. New driving tests pin all three registrations: positive get-by-id tests for both siblings (seeded row → 200 with the row body — these fail against the brace spelling) and the existing not-found test now asserts the handler's own 404 body shape (`{"error": "not found"}`), which the fallback's NOT_IMPLEMENTED shape can no longer satisfy vacuously. Path contracts, tiers, and handlers are unchanged. (#372)

## [0.3.0] - 2026-10-04

### Added
- **Architecture Designer (Phases 0–7)**: a first-class surface for declaring desired CHV topologies (servers, networks, datastores, instances, backups, RBAC) as YAML or via a Svelte Flow canvas, with fleet validation, plan generation, idempotent apply, and drift detection. Six SQLite tables, 18 BFF endpoints under `/v1/architectures/*`, two new crates (`chv-architecture-validate`, `chv-architecture-reconcile`), full UI under `/architectures` with 6 detail tabs (overview, canvas, yaml, plan, runs, drift). Production environments require `Admin` role; non-production stays operator-applyable. 798 cargo tests, 23/23 architecture E2E specs, permission matrix asserting 54 (route × role) cases plus an exhaustiveness meta-test, release-only perf gate (269µs vs 2s budget on 800-NIC-edge topology), TTL boundary tests pinning `>` semantics at T0+15m. ADRs 037–042 all `Accepted`. Tracking issues filed for periodic retention pruner and pre-existing E2E redirect flakes. Release notes: [`docs/release/architecture-designer-release-notes.md`](docs/release/architecture-designer-release-notes.md). GO/NO-GO disposition: [`docs/specs/architecture-designer/go-no-go-2026-06-16.md`](docs/specs/architecture-designer/go-no-go-2026-06-16.md). Phase PRs: [#112](https://github.com/kubedoio/chv/pull/112), [#113](https://github.com/kubedoio/chv/pull/113), [#114](https://github.com/kubedoio/chv/pull/114), [#124](https://github.com/kubedoio/chv/pull/124), [#125](https://github.com/kubedoio/chv/pull/125), [#126](https://github.com/kubedoio/chv/pull/126), [#127](https://github.com/kubedoio/chv/pull/127), [#128](https://github.com/kubedoio/chv/pull/128), [#130](https://github.com/kubedoio/chv/pull/130).
- **ADR-022 (design declaration): explicit firmware and direct-kernel VM boot model.** Defines the VM boot architecture ahead of implementation: two explicit boot modes (`firmware`, `direct_kernel`) with their HTTP/JSON and CLI value spellings, content-addressed boot artifacts (digests in new durable state, not node-local resolved paths), a hard no-silent-fallback rule between modes, and restart, migration, snapshot, security, observability, and qualification semantics, plus the normative CHV VM boot contract v1. Status `Proposed`; no runtime code in this release — firmware remains the default and the only qualified boot mode until direct-kernel boot is separately real-KVM-qualified (it must not reuse the firmware-based qualification image as its target contract). ADR: [`docs/specs/adr/022-dual-vm-boot-model.md`](docs/specs/adr/022-dual-vm-boot-model.md); implementation handoff plan: [`docs/prompts/adr-022`](docs/prompts/adr-022). ([#455](https://github.com/kubedoio/chv/pull/455))
- **Packaging (Web UI serving path — issue #423)**: the `chv-controlplane` `.deb`/`.rpm` now ship an example reverse-proxy configuration at `/usr/share/chv/examples/chv-example.conf` — a direct adaptation of the installer's qualified nginx topology (statics with SPA fallback, `index.html` no-cache, immutable `/_app/` caching, `/api/`+`/v1/` proxied to the loopback BFF, `/ws/` serial-console websocket proxying with upgrade handling) — giving the previously orphaned `/usr/share/chv/ui` tree a documented serving path in package-mode installs, with the operator steps in `docs/DEPLOYMENT.md`. Serving-from-packages via this path is honestly labeled **[CODE-SUPPORTED, UNQUALIFIED]** until a container qualification leg exists. The fail-closed "packages provide layout only" contract is intact: the conf is a doc-file, and nothing installs, enables, or starts a web server. ([#449](https://github.com/kubedoio/chv/pull/449))

### Changed
- **Hypervisor (Cloud Hypervisor) qualified pin: v43.0 → v53.0, with sha256 digest verification in the installer (issue #448)** — the headline operational change of this release. At 0.2.0 the installer downloaded upstream v51.1, a version no qualification milestone had ever run against (issue #422; first pinned back to the qualified v43.0 by [#442](https://github.com/kubedoio/chv/pull/442)); this release moves the qualified pin to v53.0 — the version the six-leg D6-(b) re-qualification campaign ran against. Runtime-proof evidence: [`docs/evidence/vmm-requalification/v53.0/`](docs/evidence/vmm-requalification/v53.0/). Security: closes the **CVE-2026-27211** / GHSA-jmr4-g2hv-mjj6 exposure (High; host-file exfiltration via QCOW backing-file abuse; affected v34.0–v50.0) **with runtime proof** — the full chain was reproduced at v43 under the CHV invocation shape and fails closed at v53 on every entry point — and closes **CVE-2026-45782** / GHSA-f47p-p25q-83rh (High; use-after-free in virtio-block async I/O, guest-triggerable with default async block I/O; affected v21.0–v51.1) at the records tier; no newer advisory affects v53.0. Landlock stays off — leg 06 proved no CHV-side change is needed at v53 (`backing_files=false` plus the agent's existing `image_type` pinning; `image_type: Raw` was proven *not* to protect v43). The installer now verifies the sha256 digest of both downloads (`cloud-hypervisor-static` and `ch-remote-static`), closing the supply-chain gap found by the campaign; digest and version move together from now on. Functional gains at v53.0: disk-image locking; the M4.3 #345 stop wedge is gone (clean v43-control A/B); the upstream v50.0 serial fixes (pty flush gate, socket fd leak) and v53.0 pre-connect buffering are in. Known cost — the v53.0 serial defects: the silent serial-manager thread death survives the upgrade (contained by the agent's mitigation layers: the reboot force-rotation, the #409 heal detector, and the #469 drain-continuously reader below), and upstream #8322's flush-session delivery stalls for any reader with inter-read gaps (contained by the same drain-continuously reader); the serial-console gate above KVM-VERIFIED survives unchanged. Existing hosts keep v43.0 until they reinstall or reprovision (the already-installed branch of the installer is unchanged; upgrade semantics remain ADR-007/D8 territory) — such hosts remain in the CVE-affected range. ([#468](https://github.com/kubedoio/chv/pull/468))
- **Storage (stord, behavior change — issue #395)**: the migration *client* TLS config is now gated on `migration.enabled` exactly like the receiver half: setting any client field (`client_cert_path`, `client_key_path`, `ca_cert_path`, `dest_server_name`) while `migration.enabled = false` is a **startup error** instead of a silently ignored half-configuration. Such configs were almost certainly mistakes (an operator who believes migration is off must not discover a configured identity only when it silently does nothing); they now fail fast at startup, which is the point. `enabled = false` with no client fields still starts cleanly as a migration-unavailable stord.
- **Fabric provider pin: `o3kio/fabric` v0.1.2 → v0.1.5** (ADR-021). Hardening only; no provider API changes — `chv-nwd-core` compiles against the same `fabric-plan`/`fabric-linux` surface and the in-CI conformance suite (now 25 cases) passes unchanged. v0.1.3: endpoint values and journaled plans re-validated on read (fail-closed on parseable-but-invalid journals). v0.1.4: `remove_network` converges when the fabric namespace survives but the WireGuard link does not (previously wedged with an orphaned ownership entry); public-key shape (43 base64 characters + one trailing `'='`) validated on both the parsed and the deserialized path; the private-key publish never replaces an existing destination. Upstream details: `o3kio/fabric` CHANGELOG for [0.1.3]–[0.1.5].

### Fixed
- **Agent (serial console — issue #469)**: reconnecting or adopted consoles now recover the full buffered backlog instead of truncating it. The console broadcaster's per-connection read loop read through `tokio::fs` (one blocking-pool dispatch plus a runtime wakeup per read) and awaited the scrollback `RwLock` between reads; both gap classes could let Cloud Hypervisor v53.0's serial flush session hit `EAGAIN` and silently stop delivering (upstream #8322: one-byte non-blocking writes with no EPOLLOUT retry — a 20 ms-polling reader measured a 278-byte hard stop and a ~0.6–1.3 KB/s crawl against a ~74 KB backlog). The reattach reader is now a dedicated blocking-pool thread issuing plain blocking `read()`s back-to-back with no awaits between reads, keeping the socket empty through a flush session by construction — the 96 KiB one-byte-at-a-time stand-in transfers with zero session breaks, and the pinning test fails when a 20 ms inter-read sleep is injected. The boot watchdog's stall window is progress-based (any console growth resets it), so a crawling-but-alive console is waited out however far past a full-rate boot's timeline the crawl stretches, while a genuinely dead stream still times out; both semantics are pinned by tests. The reboot rotation, the heal gates and budget, the 256 KiB scrollback cap, and the WS scrollback contract are unchanged. (#469)
- **Agent (adopted VMs — issue #409)**: a VM adopted after an agent restart could sit wedged half-booted forever while `vm.info` reported `Running`. If the previous agent's serial connection was reset with unread console data in flight (e.g. the agent was SIGKILLed mid-boot), Cloud Hypervisor's serial-manager thread dies silently on `ECONNRESET` — the listener stays bound but is never accepted again, the guest's serial TX fills, PID 1 blocks in its console writes, and logind never starts. `start_vm`'s already-running branch — the first reconciliation point after adoption — now detects the proven absence of the `serial-manager` thread via a `/proc` scan and heals with the live-proven `vm.reboot` remediation, which re-creates the VM in the same VMM process with a fresh serial manager and re-binds the listener; the existing rotation then moves the parked broadcaster onto the new connection and capture resumes. Bounded to one remediation reboot per VMM generation per agent process, so a stale detection can never become a reboot storm. VMs with a live serial-manager thread, an unreadable `/proc` (e.g. hidepid), tracked (`Owned`) VMs, Pty-transport VMs, and deliberately `Paused` VMs are never selected. (#409)
- **Agent (delete after restart — issue #405)**: deleting a VM that was created before an agent restart leaked its stord volume attachments and nwd tap devices — the side-effect map lived in process memory, so the delete drained nothing while reporting success (observed live in the M4.7 fault matrix: two pre-restart deletes left orphaned taps that only the deploy teardown removed, while post-restart deletes detached cleanly). The delete drain now falls back to a durable observed-attachment source — the NodeCache that the startup rebuild re-seeds from the Core store — issuing stord `DetachVolumeFromVm` (plus `CloseVolume` where a handle was durably recorded) and nwd `DetachVmNic` inside the already-fenced delete. The fallback is idempotent and fail-open exactly like the in-memory drain (a failed cleanup step cannot fail the delete); the tracked path is byte-identical and pinned never to consult the fallback. Known residuals: a post-restart delete still cannot close handle-less stord sessions (the M2.2a durable-handle debt, narrowed but not eliminated), and network topology teardown stays with network delete / node reprovision. (#405)
- **Agent (delete/force-stop honesty — issue #351)**: `vm delete`'s force path and both of `vm stop`'s force branches removed the runtime-map entry, unlinked the api socket / pid file / persisted config, and reported success even when the SIGKILL was **refused** (an adopted pid whose identity can no longer be proven, e.g. the VMM binary was replaced on disk while the process ran) or **ineffective** (a D-state process survives SIGKILL) — leaving a live VMM holding the runtime dir, sockets, and disk while the deleted VM's state no longer referenced it (the #345 bug class). All three sites now share the #348 kill-then-confirm-death helper; on a refused or ineffective kill over a live VMM the runtime-map entry is restored (truthful state: a retry re-validates liveness, a later start refuses to double-spawn) and the operation fails loudly with the documented operator escape (SIGKILL the pid directly, then retry). Already-dead cases — a `Dead` handle, a reaped child, an adopted pid that has left `/proc` — still delete successfully; only a surviving VMM fails. (#351)
- **Agent (legacy firewall policy — issue #360)**: both legacy-mode call sites that dispatch firewall policy to nwd (`apply_network_desired_state` and the `reconcile_networks` loop) could forward a semantically empty ruleset — and nwd's engine engages default-deny even for an empty ruleset, cutting the network's guests off entirely, including DHCP. An empty ruleset is now skipped with a warning, reusing the exact predicate the core-managed path already filters with; non-empty dispatch is byte-identical (same RPC, same serialized policy bytes). Core-managed mode was already guarded and is unchanged. (#360)
- **UI/BFF (dead firewall surface — issue #355, phase 1)**: the firewall-rules editor and its `/v1/firewall-rules` CRUD were dead end-to-end — the backing `firewall_rules` table was read by nothing on the dispatch path, and the editor's field dialect (`ingress`/`egress`, `allow`/`deny`, `port_range`, …) was rejected by the engine-vocabulary validation on the real path, so the surface could only ever fail or mislead. Removed across the UI and BFF; the dead table is dropped by forward-only migration `0056` (its rows were never read, so no live configuration is lost). The qualified attach-time path (`networks/update` → `network_desired_state.firewall_rules_json` → orchestrator dispatch) is unchanged; live re-dispatch of policy updates to already-attached VMs remains open under #355. (#355)
- **Install (from-GitHub path — issue #440)**: the from-GitHub install path could not complete regardless of repository — `releases/latest` returns 404 until a stable release exists (the endpoint ignores prereleases such as `nightly`), and the fallback then constructed a `releases/download/v0.2.0/…` tarball URL that no release ever carried. The release pipeline now attaches `chv-<version>-linux-amd64.tar.gz` plus a `.sha256` checksum at the exact URL the installer constructs, through a shared tarball assembler (`scripts/release/assemble-tarball.sh`) extracted from `build-release.sh` — which also fixes workflow drift that would have shipped a tarball the installer immediately rejects (a missing `tmpfiles/chv-node.conf` the installer fails closed without, no tarball checksum, and `|| true`-guarded copies that could drop inputs silently). The installer itself now fails fast with an explanation and the documented alternatives when no stable release exists, and on a download failure probes whether a Release exists for the tag before printing the same alternatives, instead of cascading into a cryptic curl error. Success-path URL construction is unchanged; the download path activates with this release's tag. (#440)
- **Install/config correctness (issues #424, #425, #426, #430, #431)**: five small fixes — the reference `packaging/config/chv.yaml` now declares `authority_mode: core-managed` like every shipped config (the file is reference-only, but it was wrong); `install.sh`'s `GITHUB_REPO` default points at the real `kubedoio/chv` repository (the previous `cellhv/chv` default 404s — releases exist only on `kubedoio/chv`); `docs/examples/agent.toml` binary paths match the installed `/usr/bin` locations; the load-test script's default URL points at the BFF on `127.0.0.1:8080` (the previous default, port 8444, is the agent serial console); and `kvm-smoke.sh` selects the per-arch Cloud Hypervisor static asset (x86_64 unsuffixed, aarch64 `-aarch64`). (#424, #425, #426, #430, #431)
- **chvctl (dead surface — issue #427)**: `chvctl upgrade` (start/status/rollback/list) targeted `/v1/upgrades` routes that were never registered in the BFF — the command could only ever fail at runtime with a 404 (its backing orchestration stack was deleted as dead code in #213). The subcommand is removed from the CLI and from `chvctl --help`; the manual upgrade procedure remains documented in `docs/OPERATIONS.md`. (#427)
- **Packaging (RPM version ordering — issue #432)**: `scripts/version.sh` emitted RPM pre-release suffixes with `^` — RPM's *post-release* operator, which sorts above stable — and a dash-munged override form with the same trap, so a nightly or RC RPM could sort above the stable release. All RPM outputs now use the `~` pre-release operator, identical to the Debian output (`--rpm`/`--deb` are pure aliases), so `nightly < RC < stable` holds on both formats through one mechanism, proven on the real RPM version comparator. Stable-channel output is byte-identical. (#432)
- **UI (design tokens — issue #429)**: UI components consumed CSS custom properties that were never defined in `ui/src/app.css` — transitions silently not applying, status colors falling back to inherited values in light mode. The full gap set is now defined: the motion tokens (`--duration-fast`, `--duration-normal`, `--ease-default`, per DESIGN.md's Motion spec), `--shadow-glow-success`, `--radius-full`, the fifteen light-scope `--status-{healthy,warning,degraded,failed,unknown}-{bg,border,text}` tokens (following the dark block's derivation pattern), and the `--color-ink/-muted/-line/-border` aliases mapped to themed variables so both themes stay correct. (#429)
- **BFF (idempotency — issue #406)**: a retried `vm delete` of a retained VM returned `HTTP 500 INTERNAL_ERROR` instead of a clean idempotent success. The BFF derives per-resource idempotency keys (`delete-vm-<vm_id>`, `resize-vm-<vm_id>-<cpu>-<mem>`) and recorded them as plain UNIQUE INSERTs into the shared `operations` table; with the M2.5 authority-side retention keeping the VM rows after a delete, the retry re-entered the handler with the same key and the UNIQUE violation surfaced as an unhandled 500 (found live by the M4.7 fault-matrix run 1, F7). A new shared helper (`handlers/operations`) now checks for a recorded operation *before* any mutation — inside the handler's existing `BEGIN IMMEDIATE` transaction, mirroring the controlplane store's `ON CONFLICT (idempotency_key) DO NOTHING` + re-select — and a collision replays the recorded original outcome (200 with the recorded `task_id` and its current `recorded_status`) without re-executing the mutation. The delete key stays per-VM (one delete is the intent); the resize key is args-hashed so a genuinely *different* resize is a fresh operation (a per-VM key would silently replay the first outcome and swallow the new intent) while a same-args retry still replays. Covers `vm delete` and `vm resize` (the two retry-reachable surfaces with client-supplied VM ids); `vm start/stop/reboot` go through the controlplane's already-idempotent path, and `create`/`clone`/`import` embed server-generated VM ids so their keys cannot collide. First-operation semantics and retention behavior are unchanged; a genuinely unrecoverable insert failure fails closed with a 409 naming the idempotent-retry condition instead of a 500 (classified by a re-select heuristic, not sqlx error inspection — unreachable defense-in-depth under `BEGIN IMMEDIATE` + the in-tx pre-check). (#406)
- **Storage (stord, data integrity — issue #392)**: migration finalize now verifies the destination's *data*, not just the protocol. Previously the receiver replied `FinalizeAck{verified:true}` unconditionally and the sender sent an empty `volume_checksum`, so the only integrity mechanism was the per-chunk CRC32 — a corrupted, truncated, or externally modified destination volume still finalized as `Completed`. At finalize the sender now streams a full-volume SHA-256 digest over the source (via the same `read_block` path as bulk copy, never holding the volume in memory) and carries it in `FinalizeComplete.volume_checksum` in a versioned, self-describing format (`"sha256:"` + 32 raw bytes, documented in the proto); the receiver re-computes the same digest over the destination after its final flush and sets `verified` accordingly. Fail-closed on every leg: digest mismatch ⇒ `verified=false` with a precise, content-free error ("destination digest mismatch: expected sha256:…, got sha256:…" — never volume data); unknown/unsupported digest format ⇒ `verified=false` naming the format (forward-compatible detection, no silent misinterpretation); unreadable destination ⇒ `verified=false`; and the sender treats `verified=false` as a migration failure — task → `Failed` with `Status::data_loss` (same integrity class as a chunk CRC mismatch), so `Completed` genuinely means "destination verified". Per-chunk CRC32, ack semantics, and the protocol are otherwise unchanged. Cost: one additional sequential full-volume read on each side at finalize. The new e2e leg corrupts the destination file out-of-band mid-migration (past every CRC check) and asserts the migration fails with the digest-mismatch error and the task ends `Failed`. (#392)
- **Storage (stord)**: the storage-migration acknowledgment protocol now works end-to-end — previously *no* migration could ever complete (issue #391, plus two further latent deadlocks found by the first end-to-end test; all pinned by the new `tests/migration_e2e.rs`). Four data-path fixes: (1) **round-ack deadlock** — the receiver only logged `RoundComplete` and sent nothing, so the sender blocked forever waiting for a round acknowledgment after the first dirty sync round; the receiver now always answers `RoundComplete` with an `Ack` carrying its highest processed sequence number, which both acknowledges the round and flushes its ack window. (2) **ack-window flush mismatch** — the receiver acknowledged only every 64 chunks with no final flush, so any phase whose chunk count was not a multiple of 64 (at 4 MiB blocks: any volume under 256 MiB) timed out after 30 s; the receiver now flushes outstanding acks at `FinalSync` and before `FinalizeAck`, the sender drains after `RoundComplete`/`FinalSync` instead of at a point the receiver can never observe (end of bulk copy), and the FinalizeAck wait tolerates in-flight boundary acks. (3) **Init handshake deadlock** — the sender awaited the stream response before sending `InitMigration`, but the tonic server handler blocks reading the first message before responding, so the stream could never start; the sender now queues `InitMigration` before opening the stream. (4) **gRPC message-size limit** — a 4 MiB `BlockChunk` plus protobuf overhead exceeds tonic's default 4 MiB decode limit, so the receiver rejected every real chunk with `OutOfRange`; both serving paths (mTLS TCP listener and Unix socket) now accept migration messages up to 8 MiB. Fail-closed semantics are unchanged: CRC mismatches still fail the migration, out-of-bounds chunks are still rejected, sparse-zero handling is untouched, and no mTLS path was weakened. The no-TLS `FailedPrecondition` also now cites the real config keys (`migration.client_cert_path`/`client_key_path`/`ca_cert_path`/`dest_server_name`) instead of the nonexistent `migration.tls.*` section. The new end-to-end test runs the real `MigrationSender` against the real receiver served by `serve_migration_tls` on a loopback mTLS listener with `LocalFileBackend` on both sides, covering: a small (2-chunk, sub-ack-interval) volume completing with byte-exact destination; dirty sync rounds transferring concurrently written blocks; and the `PausedFinalSync` pause handshake driven through a `MigrationTaskTable` entry. (#391)
- **Control plane (dev-mode operator contract)**: `CHV_ALLOW_INSECURE=1` on a production build fails with `InsecureModeLockedOut` telling the operator to "rebuild with: cargo build --features dev" — but `chv-controlplane` had no `dev` feature to enable (it existed only on the `chv-controlplane-service` dependency and was never forwarded), making the documented dev-build path impossible. The bin crate now forwards the feature (`dev = ["chv-controlplane-service/dev"]`), CI gained a compile guard (`cargo check -p chv-controlplane -p chv-agent --features dev`), and the dev path was verified to pass both security validators and proceed into bootstrap. (prompt-03 post-merge review)
- **Storage (stord)**: the migration receiver now listens on TCP with mandatory mTLS (issue #390). Previously only the *sender* half of migration TLS existed: a stord configured as a migration destination still never opened a TCP listener, so cross-node migrations could not connect — the destination served the migration service only on its local Unix socket. New all-or-nothing `[migration]` receiver fields (`listen_addr`, `server_cert_path`, `server_key_path`, `client_ca_path`) with fail-closed startup validation (partial config, unreadable files, mismatched keypair, invalid/empty client CA bundle, or a bad listen address is a startup error; no fields = source-only stord with no TCP listener). `migration.enabled` is the master switch for the receiver too: receiver fields set with `enabled = false` are a startup error rather than a silently ignored (or silently opened) listener. When configured, `StorageServer` additionally serves `StorageMigrationService` on a TLS TCP listener via tonic `ServerTlsConfig` with `client_ca_root` and *no* `client_auth_optional` — rustls rejects peers without a valid client certificate during the TLS handshake (loopback-tested: no-cert and untrusted-CA clients are rejected; valid-identity clients complete a gRPC round trip). The Unix-socket serving surface (both services, 0600 socket, group ownership) is unchanged and no mTLS path was weakened. (#390)
- **Storage (stord)**: wired the storage-migration mTLS path end-to-end (previously hard-coded `None`). Added a `[migration]` config section (`enabled` plus `client_cert_path`, `client_key_path`, `ca_cert_path`, `dest_server_name`) with fail-closed startup validation: missing fields, unreadable files, a malformed/empty CA bundle, or a mismatched keypair is a *startup error*; there is no plaintext fallback and no skip-verify option; PEM/key material is never logged. `chv-stord` now installs the rustls ring crypto provider and passes the validated `MigrationTlsConfig` into `StorageServer`. Example config documents file ownership, permission, and rotation expectations. (#232)
- **Control plane**: replaced the `CHV_ALLOW_INSECURE=1` startup `panic!` in `PeerIdentityInterceptor::new` with typed, non-panicking startup validation. `validate_security_mode` runs during bootstrap *before* any listener/interceptor is constructed; a build without the `dev` feature that requests insecure mode now exits with a clean, operator-greppable `InsecureModeLockedOut` error instead of panicking. Defense-in-depth: the interceptor constructor returns the same typed error. (#233)
- **Architecture Designer dashboard logged users out on mount.** `getArchitectureDrift` accepted a placeholder `_fetch` parameter where a token argument should have been; the dashboard fan-out at `/architectures` called it without a token, the BFF returned 401, and the global `bffFetch` 401 handler redirected the user to `/login`. The `.catch(() => null)` at the call site suppressed the rethrown `BFFError` but not the redirect. Function signature now takes `token?: string` and forwards it into `bffFetch`; both call sites (dashboard fan-out + drift store) pass `getStoredToken() ?? undefined`. Three Vitest regression tests pin the token-forward, signal-forward, and explicit-undefined contracts.

## [0.2.0] - 2026-05-29

### Added
- Serial console backend: PTY lifecycle, JWT token gating, WebSocket proxy via BFF (`/ws/vms/{id}`)
- Hypervisor settings: DB schema, BFF CRUD, and orchestrator default-merge logic
- GitHub Actions CI pipeline: Rust check/clippy/test + UI build on push/PR
- Design system revision: aligned `DESIGN.md` with actual CSS implementation (warm earthy palette, IBM Plex typography)
- UI pages: Snapshots, Metrics (Chart.js), Export/Import, User management, API tokens
- Network firewall rule viewer and storage pool list in UI
- VM list enhancements: status filters, bulk actions, and improved state indicators
- Network mutations end-to-end (B1): `StartNetwork`, `StopNetwork`, `RestartNetwork` lifecycle RPCs across proto → BFF → control plane → agent → NWD
- Hypervisor settings UI page (`/settings/hypervisor`): global defaults editing, profile management, apply-profile
- CreateVMModal Advanced section: per-VM hypervisor overrides (cpu_nested, cpu_kvm_hyperv, memory_shared, memory_hugepages, iommu, watchdog, serial_mode, console_mode)
- Console token LRU cache: bounded replay prevention (2048 entries) replacing unbounded `HashMap`
- Orchestrator merge tests: 5 unit tests covering VM override precedence, global fallback, defaults on failure, and post-merge validation
- Agent daemon parity wiring: `get_volume_health` and `get_network_health` wired into reconcile loop; TODOs added for remaining methods pending desired-state schema extensions
- UI component reorganization: 10 feature folders (`vms/`, `nodes/`, `networks/`, `storage/`, `settings/`, `tasks/`, `events/`, `shell/`, `primitives/`, `shared/`) with barrel exports
- Command palette (`Ctrl+K`): fuzzy-search navigation modal with 16 commands grouped by category
- DataTable modularization: extracted `Selection`, `Sorting`, `Visibility` into `shared/datatable/` sub-modules
- Dashboard refactor: extracted `dashboard.ts` helpers and `dashboard.svelte.ts` store; reduced `+page.svelte` from 635 → 292 lines
- Quota enforcement (B3): atomic quota checks at VM-create time with structured `QUOTA_EXCEEDED` errors
- Backup backend (B2): `backup_jobs`, `backup_schedules`, `backup_restores` tables + `BackupRepository` + BFF REST handlers
- RBAC middleware (B6): role-based access control (`Viewer`/`Operator`/`Admin`) on all BFF routes
- Operation ID propagation (A6): `x-operation-id` gRPC metadata across control plane → agent → stord/nwd with tracing spans
- LVM device policy (A7): `io_scheduler` and `read_only` wired in `set_device_policy`; `cache_mode` warned as creation-time only
- Pre-migration SQLite backup hook (I5): automatic DB backup before migrations with 10-backup rotation
- Automated version bump (I6): `scripts/bump-version.sh` + `make bump-version` syncing `VERSION`, `Cargo.toml`, `package.json`, docs
- Nginx WebSocket proxy (I3): `/ws/vms/` location with upgrade headers and timeout config
- Dark mode: full implementation with `UserMenu` toggle, completed `[data-theme="dark"]` tokens, fixed `Button`, `Card`, `Modal`, `Input`, `Select`, `SearchModal` for dark backgrounds
- Client-side API cache (`api-cache.svelte.ts`): vanilla Svelte 5 runes cache with TTL (30s lists, 60s details), stale-while-revalidate, and mutation invalidation; integrated into Dashboard, VMs, Nodes, Networks pages
- Playwright E2E expansion: 3 new test files (`navigation.spec.ts`, `vms.spec.ts`, `settings.spec.ts`) covering sidebar nav, command palette, logout, VM list, create modal, hypervisor settings
- Volume snapshot/clone schema (migrations `0025`): `snapshot_op`, `snapshot_name`, `clone_source_volume_id` in `volume_desired_state`; `parent_volume_id` in `volumes`; wired in reconcile loop and agent server
- Network services schema (migrations `0026`): `firewall_rules_json`, `nat_rules_json`, `dhcp_scope_json`, `dns_enabled`, `dns_scope_json` in `network_desired_state`; wired `set_firewall_policy`, `set_nat_policy`, `ensure_dhcp_scope`, `ensure_dns_scope` in reconcile loop
- Backup worker: scheduled VM backups with S3/NFS shipping, retention enforcement (count + days), retry logic
- S3 credential encryption at rest: AES-256-GCM with key from `CHV_ENCRYPTION_KEY` or `CHV_JWT_SECRET`
- Atomic schedule claim: optimistic locking on `last_run_at` prevents duplicate scheduled jobs
- Disaster recovery runbooks: 5 operational runbooks covering VM snapshot restore, volume snapshot restore, backup artifact restore, control plane DR, and full site recovery

### Changed
- `WEBUI_CHANGES.md` deprecated in favor of CHANGELOG; see [docs/WEBUI_CHANGES.md](./docs/WEBUI_CHANGES.md) for historical reference only
- Systemd service files: all services now use `KillMode=mixed` and `TimeoutStopSec=5` for clean shutdown
- UI design token alignment: `app.css`, `tailwind.config.cjs`, and 8 components aligned to earthy palette (`#8f5a2a` primary, `#3f6b45` success, `#9a6a1f` warning, `#9b4338` danger)
- BFF hypervisor settings router: RESTful GET/PATCH/POST routing with backward-compatible POST fallbacks
- Agent `cpu_kvm_hyperv` conflation removed: field now independent of `cpu_nested`
- `app.css` Tailwind migration: removed global utility duplicates (box-sizing, headings, sr-only, etc.); reduced from 387 → 306 lines
- UI design tokens fully aligned: earthy palette applied to `app.css`, `tailwind.config.cjs`, and all 8 drifted components
- `tailwind.config.cjs`: mapped custom colors to CSS custom properties with dark-mode support
- **License:** Changed from MIT to Apache-2.0 across all crates and the UI package

### Fixed
- Agent console port collision on restart (systemd `KillMode=mixed`)
- Database ownership on fresh deploy (`chown chv:chv` in install scripts)
- Design token drift in `Button.svelte` and `VMMetricsWidget`
- Hypervisor settings HTTP methods in BFF router (`.post()` → `.get()` for reads)
- Serial console design doc filename reference (`console.rs` → `console_server.rs`)
- `tokio-tungstenite` unnecessary dependency note in serial console implementation plan
- Inter-ADR cross-reference gaps (partition policy ↔ state machine, drain semantics, supervision during upgrades)
- All ADRs missing dates
- Dead code removal: deleted unused `hypervisor_settings_validator.rs` from control-plane-service
- Post-merge validation: orchestrator now validates `iommu=true` requires `memory_shared=true` before dispatch
- Serial console PTY resize: verified end-to-end wired (frontend `VmConsole.svelte` → WebSocket JSON → `ioctl(TIOCSWINSZ)`)
- Race condition in scheduled job creation eliminated via optimistic locking (`try_claim_schedule_run`)
- Count-based retention pruning now cleans up remote artifacts before deleting DB rows
- BFF duplicate JSON keys removed from backup response builders

## [0.1.0] - 2026-05-10

### Added
- SemVer versioning policy (`docs/release/versioning-policy.md`)
- `VERSION` file standardized to SemVer (`0.1.0`)
- `scripts/bump-version.sh` updated for SemVer (MAJOR.MINOR.PATCH)
- Rich CLI version output in `chvctl` with git SHA, build date, and release channel
- Build metadata injection via `cmd/chvctl/build.rs`
- `scripts/version.sh` for runtime version querying
- `scripts/smoke-version.sh` for automated version validation
- CI version validation: `VERSION` format check, `Cargo.toml` sync check, `chvctl --version` smoke test

### Changed
- Migrated from four-segment version scheme (`0.0.0.4`) to Semantic Versioning (`0.1.0`)

## [0.0.0.2] - 2026-04-14

### Added
- Rust control plane Phase 1 foundation with inbound gRPC and HTTP admin APIs
- `chv-controlplane` binary with optional mTLS for gRPC and axum-based admin server
- `ControlPlaneService`, `LifecycleService`, `ReconcileService`, `EnrollmentService`, and `TelemetryService` implementations
- SQLite-backed repositories: nodes, desired state, observed state, bootstrap tokens, network exposures
- Structured error mapping to tonic::Status with sanitized user-facing messages
- Operation journal for VM lifecycle with idempotency via resource fingerprinting
- Desired-state fragment parsers with strict validation and `deny_unknown_fields`
- Certificate enrollment with optional CA-backed issuer and bootstrap token validation
- HTTP admin endpoints: health, ready, nodes list, and Prometheus metrics
- Expanded integration tests for store, service, and API layers

### Removed
- Legacy Go control plane (`legacy/go-controlplane`) and stale references

## [0.0.0.1] - 2026-04-10

### Changed
- Simplified docker-compose configurations by removing agent service (runs on bare-metal hosts)
- Changed controller port mapping from 8080:8080 to 8088:8080 to avoid conflicts
- Removed agent dependency from controller service

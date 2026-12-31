# Wave 6 open-issue qualification and hugepages execution plan (2026-12-27)

**Status:** bounded execution plan and triage record. Planning only; no
production code, capability advertisement, release status, or migration is
changed by this document.
**Baseline:** `origin/main@6db401bb69c9bead0e38d9f1636099436046283d` (`Merge pull
request #1290 from o3kio/evidence/1254-balloon-live`). Current migration heads
are Core `0019_inject_nmi_operation.sql` and CP
`0113_vm_balloon.sql`.

**Predecessor analysis:** the full 30-issue audit and the Wave 5 increment are
recorded in
`docs/plans/2026-12-27-wave5-open-issue-triage-and-1253-identity-evidence.md`
on `evidence/1253-boot-identity-reuse` (`ae264b85`), proposed in
[PR #1291](https://github.com/o3kio/chv/pull/1291); it must be preserved. Wave
6 execution branches start from `origin/main` after Wave 5 lands (or from a
rebase on its merged commit), not by rewriting Wave 5.

## 1. Open-issue inventory (30 issues at baseline)

Open issues were re-checked against GitHub and the merged history on
2026-12-27. Since Wave 4, evidence PRs closed `#1252`, `#1254`, `#1258`, and
`#1259`. There is no remaining fast code-only bug fix that is unblocked by a
product decision, qualification gate, or bounded design.

| Issue | Disposition | Current state and next action |
|---|---|---|
| `#186` | Design-first backlog | VMware assessment/import path needs an assessment and import contract. Not a Wave 6 lane. |
| `#480` | Lab backlog | Full-stack nested-virtualization test scenario; not an isolated code fix. |
| `#865` | Epic/design-first | E03 VLAN-aware cluster networking; needs design and slicing. |
| `#866` | Epic/design-first | E04 snapshot/clone in core-managed mode; large Core/CP/stord/runtime capability. |
| `#869` | Epic/design-first | E07 NFS storage class with single-writer lease; storage/lease design. |
| `#870` | Epic/design-first | E08 offline volume migration local to NFS; depends on storage-class and migration design. |
| `#871` | Epic | E09 live migration v1; `#1246` is only its mTLS sub-lane. |
| `#872` | Epic | E10 rolling upgrade and host evacuation; orchestration/recovery epic. |
| `#873` | Epic/design-first | E11 backup and restore v1; new product surface. |
| `#875` | Epic/field qualification | E13 hardening, scale, chaos, and field qualification. |
| `#974` | Decision-blocked | Never-materialised boot-volume leak. Needs explicit Option A (standard `DeleteVolume` tombstone) vs Option B (hard delete) ruling plus narrow boot-kind `DeleteVolume` authority approval before any implementation. |
| `#1024` | Deferred post-stable | YAML parser migration to `serde-saphyr` 3.x is explicitly post-`v0.4.0`. |
| `#1028` | Deferred post-stable | Dedicated `chv-stord` user is a post-`v0.4.0` packaging/privilege change. |
| `#1050` | Tracking epic | Legacy authority retirement. Rows 5, 8, 9, and 16 remain incomplete; no retirement claim. Online tokens stay default-off/unqualified. |
| `#1051` | Refactor backlog | Split oversized modules; large mechanical cross-cutting refactor, not a quick win. |
| `#1112` | Epic/design-first | E14 active-passive control-plane replication and recovery. |
| `#1193` | Tracking epic | Day-2 VM operations and ergonomics; stays open while child issues remain. |
| `#1203` | Qualification-gated | Offline resize merged; online resize merged behind a default-false gate. Acceptance now needs O3 nested-KVM/guest-filesystem lab evidence before any enablement/advertising. |
| `#1204` | Design merged, unimplemented | Live CPU/memory hotplug per ADR-052. Needs maintainer rulings from the existing B4 plan and is high-risk; not a Wave 6 lane. |
| `#1208` | Decision-blocked | Streamed BFF-to-stord image upload. Maintainer decisions D1-D8 in the design plan must be recorded before coding. |
| `#1213` | Decision-blocked | Stopped-VM ISO media and boot-order editing. Seven maintainer decisions in the plan block implementation. |
| `#1244` | Tracking epic | Cloud Hypervisor v53 capability parity; stays open while children remain. |
| `#1246` | Qualification-gated | `tls_dir` migration memory-stream implementation merged (`#1287`) with ADR-056; unqualified. Remaining gaps are live nested-KVM/packet-capture evidence for both `tcp:` paths plus full ADR-056 §11 refusal-matrix and §12 pinned-binary assumption verification. |
| `#1253` | Qualification-gated | Direct-kernel implementation merged (`#1281`) plus initial live evidence and Wave 5 boot-identity-reuse evidence. Remaining gaps include full-stack control-plane path, full agent restart, snapshot/restore, cross-host migration, and wider guest coverage. |
| `#1255` | Design-first backlog | VFIO PCI passthrough needs IOMMU/security/device-assignment design. |
| `#1256` | Partially implemented | ADR-055 plus slice 1 merged (`#1284`). Slice 2 (`memory.hugepage_size` and cross-VM/migration capacity accounting) is normative but unimplemented and cross-layer. |
| `#1257` | Design-first backlog | virtio-fs host shares need threat model, daemon lifecycle, and confinement design. |
| `#1260` | Backlog | Advanced CH device backends need product/design prioritization. |
| `#1261` | ADR backlog | Confidential VMs with SEV-SNP/IGVM need architecture and attestation design. |
| `#1262` | Tracking backlog | Post-v53 Cloud Hypervisor features for next VMM re-qualification. |

## 2. Wave 6 selection and sequencing

Wave 6 advances the qualification-gated work that is closest to closing named
acceptance gaps, plus one design-gated cross-layer implementation lane. It does
not reopen decisions or enable any capability token.

| Lane | Issue(s) | Branch / worktree | Primary scope | Migration |
|---|---|---|---|---|
| L1 | `#1203` | `evidence/1203-online-disk-resize` / `/tmp/opencode/chv-1203-qual` | ADR-053 Phase O3 online disk-resize nested-KVM qualification evidence | None |
| L2 | `#1246` | `evidence/1246-migration-tls-qual` / `/tmp/opencode/chv-1246-qual` | Live nested-KVM + packet-capture mTLS migration qualification for both `tcp:` paths | None |
| L3a | `#1253` | `evidence/1253-fullstack-lifecycle` / `/tmp/opencode/chv-1253-fullstack` | Full-stack direct-kernel create/boot lifecycle and full `chv-agent` process-restart evidence | None |
| L3b | `#1253` | `evidence/1253-snapshot-migration` / `/tmp/opencode/chv-1253-snap-mig` | Live direct-kernel snapshot/restore and cross-host migration evidence; depends on L2/L3a lab setup | None |
| L4a | `#1256` slice 2 design | `docs/1256-hugepages-slice2-design` / `/tmp/opencode/chv-1256-slice2-design` | Design amendment pinning model, host inventory, durable reservations, migration/restore rules, typed errors, and evidence plan | None |
| L4b | `#1256` slice 2 implementation | `feat/1256-hugepages-slice2` / `/tmp/opencode/chv-1256-slice2` | Explicit `memory.hugepage_size` policy and host hugepage capacity accounting end to end; starts only after L4a is reviewed | CP `0114_vm_hugepages.sql` if additive carrier is confirmed (see §4) |
| L5 | `#974`, `#1208`, `#1213` | No implementation branch yet | Maintainer decision checkpoints; create bounded implementation plans only after rulings | None until approved |

**Suggested order and dependencies:**

1. **L1 and L4a** are the lightest disjoint lanes and can start first; L4a is
   docs-only and must not touch production code or migrations.
2. **L2** can run in parallel with L1 when lab capacity allows; it needs a
   multi-node/nested-KVM environment and packet capture.
3. **L3a** needs the full stack (`chvctl -> BFF -> CP -> agent -> nwd`) under
   nested KVM; start after Wave 5 evidence is merged so its assertions build on
   the recorded identity-reuse baseline.
4. **L3b** starts only after L2's migration lab environment and L3a's
   full-stack environment are usable; otherwise keep it as the next wave rather
   than improvising partial evidence.
5. **L4b** starts only after L4a is reviewed and merged (or otherwise accepted
   as the design gate) and after the CP migration slot is confirmed free.
6. **L5** decisions may be requested at any time. Approved decisions trigger a
   separate bounded implementation plan; they do not silently enter Wave 6.

## 3. Shared rules

- Every branch starts from current `origin/main` after Wave 5 lands (or is
  rebased onto it). Do not stack branches; L4b and L3b explicitly wait for
  their prerequisites.
- One owner per shared file/hunk. Do not edit `CHANGELOG.md`, `Cargo.lock`,
  `ui/package-lock.json`, historical migration files, or pinned historical
  migration hashes.
- Evidence lanes (L1, L2, L3a, L3b) are expected to be docs/evidence-only. If a
  live run exposes a product defect, record the failure and either fix it in a
  clearly disclosed follow-up slice with regression tests or stop and report;
  never change production behavior merely to make the evidence pass, and never
  claim qualification until the re-run passes.
- Never hand-edit `gen/rust/`; regenerate via a workspace build and commit only
  affected generated output.
- Preserve single-writer/Core authority, typed refusals, fail-closed behavior,
  and existing legacy fences. Do not add legacy fallbacks or capabilities.
- Use `tracing`, not `println!`, in library crates. Avoid panics in service
  code and use `chv-errors` structured errors.
- No UI/CLI/capability-token enablement is in scope for Wave 6. Evidence may
  support a later ADR-053 O4 or `#1256` enablement review, but advertising
  tokens is a separate gated step.
- PRs use `Refs #<issue>` only (never closing keywords), include exact scope,
  tests/evidence, non-claims, and high-risk disclosure where applicable.
  Commit messages are signed. Run an independent read-only review loop, fix all
  findings, and re-review until `NO FINDINGS`.
- Truthfulness: keep an issue open and state the gap explicitly when an
  acceptance criterion is not met. Passing unit tests alone are never
  qualification.

## 4. Migration reservations

Current heads are Core `0019_inject_nmi_operation.sql` and CP
`0113_vm_balloon.sql`.

- **L1, L2, L3a, L3b:** no migration expected. Do not create or edit migration
  files.
- **L4b (`#1256` slice 2):** reserve the next free additive CP migration
  `0114_vm_hugepages.sql` only if L4a confirms additive typed CP carriers are
  required (for example VM hugepage policy on `vm_desired_state` and/or node
  hugepage inventory facts if existing columns cannot carry truthful values).
  The new file must be added without modifying historical migrations and its
  hash added to `tests/fixtures/immutable-migrations.sha256`. No Core migration
  is expected; if implementation proves one unavoidable, stop and return for
  an explicit Core `0020` reservation rather than taking it silently.
- **L5 (`#974`, `#1208`, `#1213`):** no slot is reserved now. If maintainers
  approve an implementation, allocate the next free CP slot after L4's decision
  (`0115` if `0114` is used) and a Core slot only if required, and update the
  plan/reservation table before opening an implementation PR.
- No lane may edit a historical migration or a pinned historical hash entry.

## 5. Lane L1 — `#1203` online disk-resize qualification (ADR-053 O3)

### Existing state and gap

Online resize code is merged behind a default-false CP/BFF gate and
`online-volume-resize` token is unadvertised. ADR-053 Phase O3 requires a
bounded nested-KVM qualification using pinned Cloud Hypervisor v53.0; no such
evidence exists yet. See
[`053-online-volume-and-network-attachment.md`](../specs/adr/053-online-volume-and-network-attachment.md)
and
[`2026-12-23-day2-phase-c-and-o2a-online-volume-resize-plan.md`](2026-12-23-day2-phase-c-and-o2a-online-volume-resize-plan.md).

### Scope

- Run a release-profile nested-KVM harness against pinned
  `/usr/local/bin/cloud-hypervisor` v53.0, starting from `origin/main`, with an
  explicit guest matrix (at minimum the Ubuntu 24.04 ext4 local-raw guest; add
  another representative guest/image family if the lab supports it, otherwise
  record the gap rather than claiming universal coverage).
- Prove online `/vm.resize-disk` on a running VM with a matching virtio disk
  id, exact old/new sizes, and no VM downtime.
- Observe guest block-device capacity refresh, the required guest rescan/uevent
  and filesystem-growth operator procedure, and truthful pre/post capacity.
- Exercise no-op/retry idempotence, storage-grown/device-pending failure,
  lost-reply/restart inspection, refusal cases that must not degrade to a
  stopped/offline path, and interaction checks with lifecycle races (start/
  stop/reboot/pause), stord/nwd/agent restart, and the documented
  snapshot/migration/stopped-path limits. Record which of these are live-proven
  versus only covered by existing automated tests; keep `#1203` open for any
  remaining O3 item.
- Record exact commit, artifacts, commands, guest image/kernel, markers,
  hashes, and non-claims.

### Deliverables and boundaries

- Evidence file under `docs/evidence/`, for example
  `docs/evidence/online-disk-resize-1203.md`, plus any required evidence index
  update.
- Keep `#1203` open if any O3 acceptance item is unproven; record **no
  capability advertisement, no O4 enablement, no UI/CLI online verb, and no
  guest-universal filesystem-growth claim**.
- Do not expand this lane to O3 online disk attach or live NIC attach
  (`online-volume-attach` / `online-nic-attach`); those tokens remain
  default-off/unqualified and continue to block ADR-053 O4 and `#1050` rows
  8/9/16.

## 6. Lane L2 — `#1246` live mTLS migration qualification

### Existing state and gap

ADR-056 and the fail-closed `tls_dir` implementation are merged, but
[`migration-memory-stream-tls-1246.md`](../evidence/migration-memory-stream-tls-1246.md)
explicitly records that no nested-KVM migration or packet-capture qualification
was performed. The remaining list is:

- separate live runs of both `shared_storage_memory` and `local_precopy` `tcp:`
  paths, with explicit disclosure if either path is proven only at adapter
  level rather than through full CP orchestration;
  - **2026-12-31 scope note (approved and effective 2026-12-31):** the
    [approved issue #1399 disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)
    (approved by maintainer `senolcolak`,
    [decision comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078))
    records Core-managed pause-first `local_precopy` as out of current
    Core-managed qualification scope and tracks `local_precopy` `tcp:` separately
    as unqualified/blocked with no encrypted-migration claim, not a shared-storage
    prerequisite; the authoritative ADR-056 §11 / cluster spec §14 item 6 /
    contract §3.5/§11 item 6 amendments are recorded in the 2026-12-31 docs PR.
    `#1246` closure no longer requires the separate `local_precopy` evidence under
    this accepted limitation but remains open/unqualified until its other gates
    pass; open follow-up #1416 tracks the `receiver_url` CLI/BFF carrier. This
    historical/current-acceptance requirement above is preserved as of its date
    and does not rewrite historical evidence.
- packet capture on the migration port range (`49152–49200`) showing TLS
  records and no plaintext guest-memory canary absent TLS;
- the complete ADR-056 §11 refusal matrix before journaling/`migration_intent`
  or HTTP/intent: missing/malformed/expired/not-yet-valid material, CA
  fingerprint/trust mismatch, wrong EKU/SAN, unsafe mode or confinement,
  insufficient validity horizon, revoked/unissued serial, missing capability
  token, absent/invalid `stream_security`, missing/unsafe generation, and
  tampered issued metadata (with numeric/unit coverage labelled separately from
  live runs);
- mismatched-CA handshake failure leaving the source observed `Running` and
  resumable with attributable diagnostics;
- generation rotation isolation during an in-flight transfer;
- confinement, cleanup, orphan-sweep, and runtime access behavior; and
- unchanged `unix:` behavior (no `tls_dir`).

Also verify the ADR-056 §12 assumptions against pinned CH v53.0: `tls_dir`
JSON/file validation and exact config-validation vs TLS error stage; IPv4
destination hostname verification against the server leaf IP SAN; key/PEM
(ECDSA P-256 PKCS#8) and chain interop; mismatched-CA source restoration and
destination liveness/stderr diagnostics; all connections encrypted with
`connections > 1`; material read/cleanup timing and VMM seccomp access to
confined `0700`/`0600` files; `advertise_address` rotation ordering; CSR
interop; and old/new peer compatibility fail-closed behavior. If any assumption
is false, update the ADR/contract/implementation before claiming qualification.

### Scope and deliverables

- Build the nested-KVM lab setup with pinned CH v53.0, two node identities,
  migration CA trust material, and packet capture on the migration port range.
- Capture concrete evidence for every item above in a new issue-specific
  evidence file, for example
  `docs/evidence/migration-memory-stream-tls-qualification-1246.md` (link it
  from the existing implementation evidence or evidence index if appropriate).
- Include exact commit, artifact hashes, commands, capture excerpts/metadata
  (no private keys), observed state transitions, and explicit non-claims.
- High-risk disclosure applies: mTLS/authz and migration data path. Keep
  `#1246` open and make no encrypted-migration, D-CL7 network-isolation, E09,
  or support-table claim unless the evidence actually proves it. In particular,
  this lane does not by itself prove D-CL7 isolation or close `#871`.

## 7. Lanes L3a/L3b — remaining `#1253` direct-kernel qualification gaps

### Existing state and gap

Implementation (`#1281`), initial live direct-kernel evidence, and the Wave 5
boot-identity reuse increment prove the narrow boot path and persisted
identity reuse. The remaining qualification gaps from
[`adr-022-direct-kernel-1253.md`](../evidence/adr-022-direct-kernel-1253.md)
are:

- live full-stack create/prepare-boot/BFF/CP/agent/nwd path;
- full `chv-agent` process restart rather than only fresh-adapter adoption;
- live snapshot/restore and cross-host migration of a direct-kernel VM;
- broader distro/image-family coverage;
- firmware-lifecycle compatibility beyond the direct-kernel regression leg;
  and
- post-hardening re-runs of initial cloud-init/userspace, networking, and
  firmware-regression legs when claimed.

### L3a — full-stack lifecycle and full agent restart

Scope: run the real `chvctl -> BFF -> CP -> agent -> nwd` path under nested KVM
with pinned CH v53.0 and a direct-kernel boot contract: prepare boot set, create
VM, start/boot to a fresh kernel/userspace marker, reboot, stop/start, and
perform a full `chv-agent` process restart while re-verifying persisted
`vm-config.json`, `vm-boot-identity.json`, boot-set digest, cmdline, payload,
and platform identity. Include one additional guest/image family and
firmware-lifecycle checks beyond the existing firmware-regression leg if the
lab supports it; otherwise record those gaps explicitly. Prefer extending the
existing `docs/evidence/adr-022-direct-kernel-1253.md` with a dated addendum or
creating a linked issue-specific evidence file.

### L3b — snapshot/restore and cross-host migration

Scope: starting from the L3a full-stack environment and the L2 migration lab
harness, prove live snapshot and restore plus cross-host migration of a
direct-kernel VM, asserting preservation of the exact v1 boot identity, boot-set
digest, cmdline, artifact paths, and platform identity, and asserting typed
refusals for missing/invalid/mismatched destination boot identity. Prove the
ADR-022 §9 destination boot-artifact resolution and verification boundary,
including missing artifact, digest mismatch, no firmware fallback, multi-node
artifact availability, and the typed migration-target digest-mismatch refusal.
Use a separate evidence addendum/file. If the lab setup cannot reuse L2/L3a
within a bounded run, stop and leave this lane for a later wave rather than
recording a partial run as qualified.

### Non-claims

L3a/L3b do not qualify direct-kernel across all distros, do not change its
support level, and do not close `#1253` unless all acceptance gaps are actually
covered. They do not substitute for `#1246` TLS qualification or prove mTLS
packet-level confidentiality themselves.

## 8. Lanes L4a/L4b — `#1256` slice 2 hugepages

### Existing state and normative rules

ADR-055
([`055-vm-performance-profiles.md`](../specs/adr/055-vm-performance-profiles.md))
already states the normative slice-2 rules: explicit `memory.hugepage_size`
policy (not inferred from profile/topology), host support/free-capacity checks
before journaling or starting, durable reservations covering stopped/starting
and running VMs so parallel starts/migrations cannot oversubscribe the pool,
typed fail-closed errors with no overcommit or normal-page fallback,
persistence across stop/start, and destination preflight on restore/migration.
Existing code has a `memory_hugepages` boolean/default and restore-marker
validation of `hugepage_size`, but no explicit durable hugepage-size policy,
host free-pool inventory, or cross-VM reservation accounting.

### L4a — design gate (docs only)

Write a bounded design amendment (for example an ADR-055 addendum or a
contract/inventory amendment) that pins before implementation:

1. **Model contract:** exact representation of `memory.hugepage_size` (units
   and naming consistent with Cloud Hypervisor v53 and existing restore
   validation), required coherence with existing `memory_hugepages` boolean and
   defaults, validation bounds/power-of-two/supported-size rules, and
   profile interaction (profiles do not infer the size).
2. **Host inventory:** how the agent reads and reports supported hugepage page
   sizes and total/free/reserved counts from the host, inventory freshness and
   withdrawal semantics, and how the CP persists/consumes it truthfully.
3. **Durable reservation accounting:** which durable VM states
   (`Stopped`/`Starting`/`Running`, restart/reconcile states, snapshot/restore,
   in-flight migrations) reserve how many hugepages; how the source/destination
   double-count is avoided during migration cutover; how capacity is
   re-validated atomically before start/restore/migration; and exact typed
   refusal codes.
4. **Runtime/restore/migration:** Cloud Hypervisor payload emission and
   persistence, restore-marker normalization/preservation/mismatch rules, the
   existing shared-memory migration check interaction, and destination
   preflight before cutover.
5. **Failure/unwind and operator inspection:** refusal before journaling/VMM
   mutation, low-capacity/parallel-start behavior, migration destination
   refusal, no implicit normal-page fallback, and non-claims (no live memory
   hotplug, no NUMA binding, no pinning/affinity, no `numa-aligned` profile
   mapping in slice 2).
6. **Migration/carrier needs and evidence plan:** confirm whether CP
   `0114_vm_hugepages.sql` and proto/inventory additions are required, and
   define the live nested-KVM hugepage qualification matrix.

### L4b — implementation (after L4a)

Implement only the agreed slice-2 scope:

- Add the explicit hugepage-size carrier through the durable Core/legacy VM
  definition, CP desired state, agent spec, and `chv-hypervisor-api::VmConfig`,
  preserving existing absent-field byte compatibility and existing
  `memory_hugepages` behavior.
- Add host hugepage inventory reporting and CP persistence if required by L4a,
  including additive proto messages/fields and generated Rust via workspace
  build.
- Enforce fail-closed host support/capacity/reservation checks before
  journaling or VMM mutation, including parallel start and migration-destination
  preflight using durable reservations for stopped/starting/running VMs.
- Emit the CH memory hugepage fields when configured, persist them, and
  preserve/validate them across stop/start, snapshot/restore, and migration.
- Add CP migration `0114_vm_hugepages.sql` if L4a confirms additive typed
  columns are needed; do not add a Core migration without an explicit slot.
- Required tests: model validation/coherence and absent-field compatibility;
  exact CH payload JSON; Core/legacy/CP/BFF parity where exposed; inventory
  parsing/reporting/withdrawal; reservation accounting across VM states and
  concurrent starts; insufficient/unsupported typed refusals before journaling
  or VMM mutation; stop/start persistence; restore/migration preservation,
  mismatch refusal, and destination-capacity preflight; shared-memory migration
  interaction.
- Qualification: if a nested-KVM host with provisioned hugepages is available,
  record live evidence (for example
  `docs/evidence/performance-profile-slice2-1256.md`) covering 2M/1G hugepage
  allocation, capacity refusal, parallel reservation, stop/start, and
  restore/migration. Otherwise record explicit non-claims and keep `#1256`
  open. Do not claim slices 3 or 4, `dedicated`/`numa-aligned` profiles, or
  slice 2 completion beyond what is implemented and tested.

## 9. Lane L5 — maintainer decision checkpoints

No implementation starts in Wave 6 for these issues. Maintainers record one
clear disposition per decision; then a separate bounded plan (with migration
slots and high-risk disclosure) is prepared.

- **`#974`:** choose Option A (standard `DeleteVolume` tombstone, recommended in
  [`2026-12-24-974-never-materialised-boot-volume-reclamation-plan.md`](2026-12-24-974-never-materialised-boot-volume-reclamation-plan.md))
  or Option B (hard delete), and approve the narrow boot-kind `DeleteVolume`
  qualification for Core-managed and legacy nodes. Data-protection high-risk
  disclosure is mandatory. No code before the decision.
- **`#1208`:** record D1-D8 decisions from
  [`2026-12-24-1208-image-upload-design.md`](2026-12-24-1208-image-upload-design.md):
  BFF-to-stord path, node-local semantics, storage location/backend
  restriction, checksum/size contract, quota/ownership and migration needs,
  legacy tab behavior, proto/tag coordination, and artifact delete/reclaim.
  Only D5 could require a CP migration; reserve the next free slot only if
  chosen, and do not edit historical migrations.
- **`#1213`:** record the seven decisions in
  [`2026-12-24-1213-iso-cdrom-boot-order-plan.md`](2026-12-24-1213-iso-cdrom-boot-order-plan.md):
  media source/privilege policy, contract naming/read-only semantics,
  boot-order eligibility/direct-kernel behavior, capability-gate policy,
  create-time parity, cloud-init follow-up, and exact Core/CP migration slots.

## 10. Validation and completion gates

- **L1/L2/L3 evidence lanes:** release-profile nested-KVM harness archived under
  `/tmp/opencode/qual-*` per prior convention; ignored temporary test files
  removed before commit; commands/markers/durations recorded; `make docs-check`
  or `scripts/check-docs-links.py`; independent read-only review to
  `NO FINDINGS`; signed commits with `Refs #<issue>` and no closing keyword.
- **L4a design lane:** documentation/link checks and independent review; no
  code or migration.
- **L4b implementation lane:** `cargo check -p <affected>`, targeted tests,
  `cargo clippy -p <affected> --all-targets -- -D warnings`, proto regeneration
  via workspace build, migration fixture/immutable-migration checks, then the
  repository gates required before declaring complete (`cargo nextest run
  --workspace --no-fail-fast`, `cargo test --workspace --doc`, workspace clippy
  and build, docs checks). High-risk disclosure for memory accounting and
  lifecycle/device behavior.
- **Global non-claims:** Wave 6 does not enable online resize/attach/NIC
  tokens, change release/stable status, close `#1050` rows without evidence,
  qualify unsupported profiles/slices, or modify release branches/tags. Stable
  remains `v0.3.0`, candidate remains `v0.4.0-rc.23`, and no stage/release
  claim is made.

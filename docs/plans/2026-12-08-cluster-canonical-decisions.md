# CHV cluster-1.0 — canonical decisions

**Status:** Proposed — 2026-12-08 (normative annex for the cluster-1.0 program)
**Owner:** cluster program
**Applies to:** ADR-030…036, `docs/specs/cluster/*`, `docs/specs/contracts/chv-cluster-*`,
`chv-live-migration-v1`, `chv-ha-policy-v1`, `chv-backup-restore-v1`,
`chv-network-model-v1`, and epics E00–E13.

This annex exists because an independent review found that the ADRs, specs,
contracts, and epics each defined their own lease state machine, cutover point,
failure timeline, quorum rule, migration field name, backup completion state, and
transport rule. Implementation agents would have followed different ones.

**Rule of precedence.** Where any cluster document conflicts with this annex,
this annex wins until it is amended and the conflicting document is updated in
the same change. Every cluster document MUST link here instead of restating a
table that already exists here.

---

## D-CL1 — Storage lease authority and states

### Authority

1. **The control plane's database is the single arbiter.** A volume write lease
   is a row in `volume_lease` with a unique constraint on `volume_id` among
   non-terminal rows. The CP commits the grant before returning it.
2. **Agents never invent an epoch.** Only the CP allocates `epoch`, monotonically
   per volume, never reused.
3. **The file on the export is a fence witness, not the arbiter.**
   `<mount_path>/.chv/leases/<volume_id>.lease` is written *after* the CP commit
   and records `{volume_id, owner_node, epoch, state, operation_id, expires_at}`.
   Its only jobs are (a) detecting that a host is running with a stale view of
   authority and (b) post-incident forensics.
4. **NFS rename and `O_EXCL` are not arbitration.** Atomic rename is not
   compare-and-swap: two hosts can both observe a stale record and both rename.
   `O_CREAT|O_EXCL` is used only to detect first creation. NFS locks (`flock`,
   POSIX) are corroboration only: they are lease-based, can be lost on server
   reboot, and MUST NOT be the exclusion authority.
5. If the witness record contains a **higher** epoch than the CP granted, the
   agent MUST refuse the grant (`NFS_LEASE_FENCED`) and report the anomaly. The
   CP is then considered behind (restore or split-brain) and MUST stop issuing
   grants until reconciled.

### States

| State | Meaning | Writable by source | Guest execution at destination |
|---|---|---|---|
| `free` | No owner. | — | — |
| `held` | One node owns write authority at epoch `E`. | yes | no (no other handle) |
| `handoff_prepared` | Source still owns `E`; destination holds a non-writable `E+1` grant for an in-flight migration. | yes | no |
| `handoff_active` | Destination owns `E+1`; source is confirmed stopped. | **no** | yes |
| `fenced` | Holder confirmed stopped or hard-powered-off; no writer. | no | no |
| `suspect` | Authority stolen by operator override; data MAY be inconsistent. | no | only after explicit acknowledgement |

`handoff_prepared` is the only state in which two hosts hold a disk-related
grant, and the destination's grant confers **no** write and **no** guest-execution
authority. That is what makes "the destination creates the same raw disk before
cutover" compatible with single-writer ownership.

### Permission matrix

| Operation | `held` | `handoff_prepared` dest | `handoff_active` dest |
|---|---|---|---|
| `vm.create` with the volume (no boot) | owner only | allowed with a handoff ticket | allowed |
| open fd for `receive_migration` | owner only | allowed (no guest run) | allowed |
| guest boot / guest vCPU execution | owner only | **forbidden** | allowed |
| write handle | owner only | **forbidden** | destination only |
| second `handoff_prepared` for the same volume | forbidden | forbidden (unique constraint) | forbidden |

The destination's `vm.create` is *standby*: the definition exists and the file is
open, but the VM is not booted. Cloud Hypervisor's receiver resumes the VM when
the transfer completes (`crates/chv-agent-core/src/migration.rs:142`,
"receive-migration completed, VM is now running"). That instant is the cutover
(D-CL2); it is physically after the source has been paused for the final round,
so guest execution never overlaps.

### Expiry, renewal, and runtime enforcement

1. Lease TTL is **30 s**; holders renew every **10 s** against the CP.
2. Expiry alone **never** transfers authority. A new grant requires the previous
   holder to be (a) confirmed `paused` or `stopped` by its agent, (b) confirmed
   hard-powered-off through BMC/PDU, or (c) explicitly overridden by an operator
   with recorded evidence, which yields `suspect` and a data-integrity warning.
3. **The agent enforces renewal failure locally.** After `t_self_pause = 30 s` of
   failed renewal the agent MUST pause every VM holding the volume through the
   local Cloud Hypervisor API. If pause is not confirmed within 10 s it MUST stop
   the VM. If neither is confirmed it MUST report `write_unfenced` and the CP MUST
   refuse all new grants for that volume (fail closed).
4. `stord` checks the epoch before returning a write handle and before permitting
   a boot. It is not synchronously interposed on guest writes; the enforcement
   point for a *running* writer is the agent's pause/stop path in rule 3. This is
   stated explicitly so no document claims data-path interposition that does not
   exist.
5. A stale-epoch holder that is still running MUST refuse new I/O; a stale holder
   that cannot be reached MUST be paused/stopped or hard-fenced before any new
   writer is authorized (D-CL3).

### Acquisition sequence (normative)

1. Agent requests a grant from the CP for `(volume_id, node, operation_id)`.
2. CP transaction: if a live non-terminal lease exists and is not superseded by a
   confirmed fence, refuse `NFS_LEASE_HELD`. Otherwise allocate `epoch = max+1`
   and commit.
3. Agent writes the witness record, `fsync`, then compares epochs.
4. On a higher witness epoch: abort, report `NFS_LEASE_FENCED`, do not boot.
5. On success: the agent may boot the VM.

Release is best-effort at detach and mandatory before `destroy`; a failed release
leaves the volume leased, which is the safe direction.

---

## D-CL2 — Migration cutover state machine

### Request

- Endpoint: `POST /v1/vms/mutate` with `action = "migrate"` — the existing
  route used by the WebUI and `chvctl`; no new migration route is invented.
- Body adds a required `mode` for new clients:
  `{ "action": "migrate", "vm_id": "...", "target_node_id": "...", "mode": "shared_storage_memory" | "local_precopy", "options": { "blackout_budget_ms": 5000, "bandwidth_limit_bytes_per_second": null } }`.
- `mode` is required by new clients. An absent `mode` is the **legacy**
  `local_precopy` path (pause-first disk migration), unchanged and still gated.
- `pause_first` is a `local_precopy` option only. It is rejected
  (`MIGRATION_PAUSE_FIRST_UNSUPPORTED`) for `shared_storage_memory`.
- Refusal codes are defined **only** in `chv-live-migration-v1` §5.1. Specs and
  epics MUST NOT introduce codes that are not there.

### Phases

| Phase | Durable record | Guest on source | Guest on destination |
|---|---|---|---|
| `Requested` | migration row | running | none |
| `Preflight` | refusal or proceed | running | none |
| `Prepared` | `handoff_prepared` per volume; destination VM created, not booted; tap pre-created | running | none |
| `Transferring` | source `migration_intent` durable before `send_migration` | running, pre-copying | receiver waiting, no guest run |
| `Cutover` | `cutover_at` = `send_migration` success | **paused by CH** | resumes at transfer completion |
| `Activating` | destination activates `E+1` | paused | running |
| `Completed` | placement committed; source tombstoned | stopped | running |
| `RolledBack` | pre-transfer failure only | resumed | destroyed |
| `NeedsAttention` | ambiguity after transfer started | stopped | running or unknown |

### Hard rules

1. The source agent MUST persist `migration_intent(vm_id, operation_id,
   destination)` **before** invoking `send_migration`. Reconciliation and the
   reaper MUST NEVER auto-resume or auto-restart a VM with an unresolved intent.
   This is the mechanism that prevents a lost CP from resurrecting the source.
2. The CP MUST pre-commit every volume's `E+1` grant as `handoff_prepared` before
   `Transferring`, in one transaction per migration. A volume may have at most one
   prepared handoff; a second concurrent migration is `MIGRATION_LEASE_CONFLICT`.
3. `send_migration` is called on the **still-running** source. Cloud Hypervisor
   performs the iterative pre-copy and pauses the VM for the final round. Pausing
   first is stop-and-copy and is forbidden for this mode.
4. `send_migration` success is the **cutover point**. After it, the source MUST
   NOT be resumed, restarted, or re-attached, even if the CP, the destination, or
   the placement commit fails. The only outcomes are forward completion or
   `NeedsAttention`.
5. The destination MUST activate `E+1` (`handoff_active`) within
   `activation_deadline = 60 s` of cutover, and the CP MUST NOT mark `Completed`
   before activation. Activation failure is `Failed`/`NeedsAttention`, never an
   automatic rollback.
6. Source cleanup releases only the source's `E` record; it MUST NOT release or
   rewrite `E+1`. Epoch bookkeeping is CP-owned.
7. If the CP dies after cutover, the destination keeps running (it is the only
   writer), the source stays stopped, and recovery completes activation and
   placement. If the CP dies before cutover, both sides are stopped or the source
   resumes only if `send_migration` was never invoked.

### Failure table

| Failure point | Source | Destination | Result |
|---|---|---|---|
| Before `Prepared` | running | none | `Failed`; retry allowed |
| After `Prepared`, before intent | running | standby, no guest | `RolledBack`; destination destroyed, `E+1` released |
| After intent, before `send_migration` call | running | standby | `RolledBack` only after intent is durably cleared and source confirms it never sent |
| `send_migration` returns error | paused or running | standby | `RolledBack` only if the source confirms it is running and no state was accepted; otherwise `NeedsAttention` |
| `send_migration` success, activation fails | stopped | running/unknown | `NeedsAttention`; no auto-resume |
| `send_migration` success, CP dies | stopped (durable intent) | running | recovery completes activation; never resumes source |
| `Completed` | stopped | running | terminal |

---

## D-CL3 — Failure timeline (single source)

| Constant | Value | Meaning |
|---|---|---|
| `heartbeat_interval` | 5 s | agent → CP |
| `t_suspect` | 15 s | 3 missed heartbeats |
| `t_unreachable` | 30 s | 6 missed heartbeats |
| `lease_ttl` | 30 s | write lease |
| `lease_renew_interval` | 10 s | holder renewal |
| `t_self_pause` | 30 s | holder pauses its VMs after failed renewal |
| `t_fence_eligible` | 60 s | `t_unreachable` + 30 s grace; fencing may start |
| `t_restart` | fence confirmed | restart never precedes confirmation |

Boundary semantics are strict `>`: a node is unreachable only after more than 30 s
without a heartbeat. Every document that needs a timer MUST cite this table; local
restatements are forbidden. A 10-second-interval restatement elsewhere in the tree
is superseded.

---

## D-CL4 — Quorum

1. **Voters** are enrolled, non-removed nodes. The denominator is the fixed
   configured voter count; it does not change when nodes are unreachable.
2. A voter counts toward the numerator only if its last heartbeat is at most
   `t_unreachable` old.
3. Quorum is `floor(V/2) + 1`.
4. Administrative state (`cordoned`, `maintenance`, `draining`) is **orthogonal**
   to liveness. A reachable cordoned node still votes; an unreachable node never
   votes regardless of its administrative state.
5. Even clusters are allowed for membership (4 voters → 3). A 2–2 partition
   cannot fail over and MUST be reported as `NoQuorum`, not as a tie-break.
   HA-lite requires at least 3 voters; it does not require an odd count.
6. Removing a node removes it from the denominator only in the tombstone
   transaction, after D-CL5/removal safety completes.

---

## D-CL5 — Control-plane identity, adoption, and split brain

1. `cp_instance_id` is a UUID generated once at first initialization and stored in
   the database. It survives restarts.
2. `cp_boot_id` is generated per process start. It is diagnostic, not authority.
3. `cluster_id` and `cluster_epoch` are stored in the database; `cluster_epoch`
   increases on promotion.
4. Every agent stores a `trusted_cp_instances` set, written at enrollment and
   changed only by an **operator-signed** trust artifact. An agent accepts only a
   CP whose `cp_instance_id` is in that set.
5. Equal `cluster_epoch` with a different `cp_instance_id` is **ambiguous
   authority**. Agents MUST fail closed (reject both) rather than accept either.
6. Promotion of a cold standby is: stop the old CP, restore DB and certificates,
   run `chv-controlplane adopt --new-instance`, which mints a new `cp_instance_id`
   and increments `cluster_epoch`, then distribute the signed trust update to
   every agent before the new CP serves. Two restores of the same backup therefore
   produce two different instance ids; each agent trusts exactly one, so split
   brain degrades to visible partial unavailability, never dual-write.
7. Certificate revocation alone is not a data-plane fence and MUST NOT be
   described as one.

---

## D-CL6 — Backup lifecycle

| State | Meaning | Counts toward RPO |
|---|---|---|
| `Uploaded` | Artifact bytes durable at the target. | no |
| `Verified` | Checksums, manifest, and `fsck -n` (or filesystem-specific equivalent) passed. | **yes** |
| `RestoreValidated` | A scratch restore with new IDs booted and passed health checks. | yes |

1. `backup_id` is deterministic: `bk-{vm_id}-{window_start_utc}-{policy_rev}`.
   `run_id` is a ULID used only for one attempt and never for idempotency.
2. Per-backup pipeline stops at `Verified`. `RestoreValidated` is required by a
   weekly drill per VM and after any config/policy change, and before a backup is
   called "restore-proven". The un-fencing of #654 requires at least one
   `RestoreValidated` artifact that includes the seed disk.
3. A failed validation does not delete the artifact; it marks it and the RPO
   watermark does not advance.
4. The no-reflink full-copy path MUST preflight volume size against measured
   export throughput and `max_pause_seconds`; if the copy cannot fit, it MUST
   refuse or require an explicitly longer window before pausing.

---

## D-CL7 — Transport isolation

1. Shared-storage live migration is **unconditional**: the migration stream MUST
   use an exclusive migration VLAN with no tenant or management access, or an
   operator-provided WireGuard/IPsec tunnel. There is no `security=required`
   toggle and no insecure override for a supported deployment. Preflight refuses
   with `MIGRATION_NETWORK_UNISOLATED`.
2. The stream is plaintext inside that boundary (Cloud Hypervisor behavior); the
   boundary is therefore a security control, not a convenience.
3. Backup targets: S3/HTTP requires TLS. NFS requires `sec=krb5p` when Kerberos is
   available; otherwise an isolated storage L2 with client-side encryption at rest
   and a recorded security sign-off (`backup.nfs.transport=isolated-l2-exception`).
   TLS MUST NOT be stated as a requirement an NFS target cannot meet.

---

## D-CL8 — Blackout measurement

1. **Canonical value** is the host timeline: `destination_running_at −
   source_paused_at`, on NTP-synchronized hosts, reported with
   `blackout_clock_verified=true|false`.
2. Guest-observed loss (ICMP/TCP probe from a probe VM on the same L2) is reported
   separately as `blackout_guest_ms` when a probe exists, else `null`.
3. If host clocks are not verified, the record carries `blackout_unknown`; the
   value is not fabricated from synthetic progress percentages.
4. The budget is an **SLO**, enforced by qualification gates (p99), not by a
   pre-cutover abort. Cloud Hypervisor exposes no dirty-rate projection through
   the current wrappers, so v1 MUST NOT claim a projection it cannot compute. An
   overrun emits `migration_blackout_exceeded` and an alert; it never rolls back a
   completed cutover.

---

## D-CL9 — Snapshot, clone, and restore ownership

The `chv-volume-backend-v1` matrix does **not** advertise NFS snapshot/clone/
restore. They are implemented by the E11 backup engine as explicit stord RPCs
(pause-consistent snapshot set, clone, restore, delete), with snapshot-lease
semantics: a snapshot holds a read epoch alongside the volume's write lease and
MUST be released after the copy completes. E04 remains local-only. E11 owns the
files and tests for all NFS primitives and depends on E07.

---

## D-CL10 — Ownership epochs

There is exactly one ownership model:

- `vm_ownership(vm_id, node, placement_epoch, lease_expires_at)`
- `volume_lease(volume_id, node, epoch, state, expires_at)`

An HA restart advances `placement_epoch` and every `volume_lease.epoch` for the
VM in **one** CP transaction, after a confirmed fence (D-CL3). There is no second
"HA ownership lease" with independent semantics. A CP crash between fence and
transaction leaves the VM unowned and stopped; recovery re-runs the same
transaction idempotently. No document may define a separate per-VM HA lease.

---

## D-CL11 — Upgrade bootstrap

1. The first upgrade **to** a cluster-capable release is **stop-based**: VMs are
   stopped, the fleet is upgraded, VMs are started. No live-evacuation claim is
   made for this bootstrap, because no N-1 release contains migration or NFS.
2. From the first release that ships E07+E09 onward, the N-1 rule applies:
   CP-first, one host at a time, live evacuation where the source is migratable.
3. Worker-first upgrade is refused, not merely untested.
4. The compatibility matrix MUST distinguish `bootstrap` from steady-state N-1.

---

## D-CL12 — Observability dictionary

E06 owns the metric dictionary. Cluster documents use only these names:

- `chv_migration_total{mode,result}`
- `chv_migration_preflight_refusal_total{code}`
- `chv_migration_blackout_seconds{mode}` (histogram)
- `chv_lease_renewal_failures_total{class}`
- `chv_cluster_quorum_state{state}`

No document may invent a parallel metric name. Existing `chv_migrations_total`
spellings elsewhere are superseded by this list.

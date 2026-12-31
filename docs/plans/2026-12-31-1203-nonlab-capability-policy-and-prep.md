# #1203 non-lab scoped online volume-resize capability policy and O4 prep (2026-12-31)

**Status:** non-lab policy and preparation document (2026-12-31). This slice
adds bounded UI/CLI/BFF read-projection controls for the scoped
`online-volume-resize` candidate only. It does **not** run or claim live
qualification, enable or advertise a capability token, change defaults or
`HostCapabilities`, alter CP/store/agent behavior, approve a staged enablement,
close an issue, update `docs/specs`, or change release/qualification truth.
`online-volume-resize`, `online-volume-attach`, and `online-nic-attach` remain
default-off and unadvertised; `#1050` remains `OPEN/NO-GO`; `#1203` stays open.

**Authoritative inputs:** [ADR-053](../specs/adr/053-online-volume-and-network-attachment.md)
§1, §2, §5–§7; the
[Wave 9 maintainer decisions](2026-12-29-wave9-maintainer-decisions.md) §3.3;
the [gap-closure and implementation-progress plan](2026-12-30-gap-closure-and-implementation-progress-plan.md)
§P1/W6; the [claim approval and qualification plan](2026-12-30-claim-approval-and-qualification-plan.md)
§Q7; the [mode feature matrix](../specs/ops/mode-feature-matrix.md); and
[`online-disk-resize-1203.md`](../evidence/online-disk-resize-1203.md).

## 1. Current truthful state

- Core-managed offline resize is qualified only for local raw `data` volumes,
  growth-only, with positive `expected_generation`, either detached or attached
  to a VM proven `Stopped` in durable desired and observed state.
- The O2a online resize carrier/stord/runtime path exists behind an internal
  default-false CP/BFF gate. The owning node must explicitly report
  `core-managed` authority and durably advertise `online-volume-resize`; absent,
  stale, malformed, or withdrawn capability evidence refuses before journaling.
- No agent advertises any online compatibility token. Online attach and live
  NIC attach remain unqualified and default-off; no online detach/replace
  exists.
- The read surfaces now expose additive, default-off evidence only. This is
  non-authorizing projection: CP/BFF admission remains authoritative, and the
  projection never mutates state or changes existing offline behavior.

## 2. Scoped candidate policy

The only candidate capability in this slice is `online-volume-resize` for the
ADR-053 §2.1 narrow scope:

- standalone local raw `data` volume with no durable NFS export linkage;
- attached to exactly one live VM durably placed on the volume's owning node
  (the attached VM's authoritative node is
  `COALESCE(vm_desired_state.target_node_id, vms.node_id)` through `live_vms`;
  missing, empty, or mismatched VM placement fails closed), with durable
  attachment ownership and an `attachment_id` that is safe and distinct from
  `volume_id`;
- owning node with explicit durable `core-managed` authority and the durable
  `online-volume-resize` capability report;
- VM desired and observed power state strictly `Running` (missing, `unknown`,
  `Stopped`, paused, transitioning, or ambiguous state fails closed);
- growth-only, bounded positive capacity, positive desired generation, safe
  owner identity, and no pending resize marker (`resize_operation_id` or
  `resize_to_bytes`);
- server admission and dispatch-time rechecks remain authoritative; a typed
  server refusal is preserved verbatim and not rewritten or retried silently.

### 2.1 Effective enablement policy

Effective use is the intersection of durable agent advertisement, CP-version
allowance, and operator enablement. A token is never inferred from a binary
field, an old dormant carrier field, a configured feature, or a legacy
endpoint. The capability remains off in production defaults today. This slice
changes no token value, no node report, and no operator flag.

### 2.2 Explicit exclusions

Out of scope and still refused/fail-closed:

- non-local storage classes (`lvm`, `ceph`, `iscsi`, `nfs`) and any durable
  export provenance;
- qcow2 or unknown/non-raw image formats;
- shrink, equal-size, zero, oversized, zero-generation, or unsafe-id requests;
- detached online resize and paused/stopped/unobserved/ambiguous VMs;
- online volume attach, live NIC attach, online detach, and online replace;
- legacy fallback, implicit stop/restart/pause/recreate, or downgrade to the
  stopped path;
- guest filesystem growth automation, partition changes, guest rescan
  automation, or any claim of guest-visible/grown capacity from host state
  alone;
- automatic retry loops or destructive rollback after partial/ambiguous
  outcomes.

## 3. Non-lab control surfaces delivered here

### 3.1 BFF additive read projection

`POST /v1/volumes/get` (`summary`) and `POST /v1/vms/get`
(`summary.attached_volumes[]`) include additive `attachment_id`,
`resize_operation_id`, `resize_to_bytes`, and `online_resize_gate`
(`capability`, `capability_name`, `authority_mode`, `core_managed_authority`,
`scope_eligible`, `vm_running`, `pending_resize`, `supported`,
`refusal_reason`). The gate mirrors admission facts and fails closed on
malformed durable attachment identity or missing/mismatched VM placement without
turning the read into a 500. For VM placement the BFF resolves the attached
VM's authoritative owning node
(`COALESCE(vm_desired_state.target_node_id, vms.node_id)` via `live_vms`) and
requires it to equal the volume owning node; `/v1/vms/get` uses its joined
`owning_node_id`. The same VM/volume owning-node check is required in CP
admission, whose hardening is in a companion PR and is not claimed to have
landed in this branch. The projection does not expand unrelated volume-detail
fields: `/v1/volumes/get` does not newly expose `owner_id` or `export_ref`; the
gate evaluates those durable columns server-side. Existing offline mutation
ingress and offline command behavior are unchanged.

### 3.2 Web UI

- The existing offline stopped-VM resize control, copy, and payload remain
  unchanged.
- The online affordance is hidden by default when the durable
  `online_resize_gate.capability` is absent or false. When durable capability is
  true, a capability-gated online action is rendered: it is disabled with a
  truthful reason/guidance when the gate is ineligible (authority, scope, VM
  state/placement, pending marker, or missing/same-as-volume attachment
  identity), and enabled only when the gate is fully supported with a durable
  `attachment_id` distinct from the volume id and locally available scope facts
  agree.
- Online mutations send explicit `online: true` plus `attachment_id` through
  `mutateWithRefresh()` and never claim completion before the device resize
  observes success.
- Online pending/accepted copy states that backing storage may grow before the
  guest device resize completes, and that the guest does **not** see the new
  capacity until the device resize succeeds; the guest may need to rescan the
  disk, and expanding the guest filesystem remains the operator's job. It never
  claims guest-visible or grown capacity from host-side storage growth alone.
- Partial `RetryPending` / `RESIZE_STORAGE_GROWN_DEVICE_PENDING` outcomes are
  rendered distinctly from success and no-effect failure, with the journaled
  cause and inspection/retry guidance; ambiguous outcomes require inspection,
  not automatic retry.

### 3.3 CLI (`chvctl`)

- Existing offline `volume resize` and `vm disk resize` contracts are
  preserved byte-for-byte; no new online verb is introduced.
- Add explicit `--online` plus `--attachment-id` flags. `--attachment-id`
  requires `--online`; `--online` requires a safe durable attachment id
  distinct from the volume id, and `volume resize --online` requires a positive
  `--expected-generation` locally. Invalid combinations fail locally before any
  request/preflight; offline resize retains its existing optional-generation
  behavior and wire shape.
- Online mode reads `/v1/volumes/get` first and fails closed locally unless the
  durable online gate and matching durable attachment identity are present;
  it then sends explicit `online: true` and `attachment_id`. Server refusal
  codes/messages remain authoritative and verbatim.
- `--wait`/`task watch` treat only terminal `Succeeded` as success and every
  other terminal status as failure. Non-terminal `RetryPending` with
  `RESIZE_STORAGE_GROWN_DEVICE_PENDING` is surfaced as a partial, not-success
  timeout/failure with the journaled cause (`online resize storage is grown and
  the device resize is pending`), so automation never mistakes pending device
  work for completion.

## 4. Required evidence before any staged enablement

This slice is not qualification and not an approval. Before a separate O4
enablement decision for `online-volume-resize` (and separately before any
attach/NIC decision), required evidence remains:

1. **O3 live qualification / remaining matrix:** nested-KVM full-stack local
   raw `data` growth-only online resize on a running VM, covering host
   storage-grown/device-exposed versus guest rescan/filesystem-growth truth;
   fault/race/lifecycle scenarios; lost-reply/ambiguous outcomes; same-operation
   retry from storage-grown/device-pending; concurrent lifecycle races;
   agent/stord/CP restart recovery and inspection; broader guest/filesystem and
   storage variants within the scoped candidate; and explicit non-claims for
   non-local/qcow2/attach/NIC/detach/replace.
2. **O4 separate maintainer decision:** capability-specific staged enablement
   with durable attachment-identity/allowance wiring as needed, qualified-agent
   token advertisement, operator enablement, high-risk review, truthful
   wording/docs, compatibility/mode/legacy-row updates only for the qualified
   scope, and `#1050` row 16 update only after that evidence and decision pass.
   Attach/NIC keep their own evidence and decisions and stay default-off until
   then.
3. **No CP change is required for this non-lab slice:** the existing O2a CP/BFF
   admission and Core/stord/runtime path already enforce the capability gate;
   this slice only projects durable facts and adds fail-closed UI/CLI controls.
   Any future enablement that requires new CP durable attachment/token/allowance
   behavior must be a separate reviewed change outside this non-lab scope.

## 5. Verification contract for this slice

Targeted tests pin: default-off capability hiding; fail-closed authority,
scope, VM-state, pending marker, detached/legacy attachment, and malformed
identity projection; UI online affordance visibility, explicit payload, and
truthful pending/partial copy; CLI local flag refusal and capability-gated
preflight/route; and non-terminal `RetryPending` partial wait behavior that is
never success. Validation stays within non-lab UI/Rust tests and docs checks;
no live KVM/lab/host-mutating command is run or claimed.

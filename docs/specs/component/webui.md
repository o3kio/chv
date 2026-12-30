# WebUI Component Spec

## Scope

The SvelteKit frontend (`/ui`) that runs in the browser and communicates with the CHV control plane exclusively via the WebUI backend-for-frontend (BFF) HTTP API.

## Responsibilities

- Render resource inventory (VMs, nodes, networks, volumes, images, templates)
- Execute lifecycle actions (create, start, stop, delete, migrate, etc.)
- Display real-time task status and operation history
- Provide VM serial console access over WebSocket (serial-only; no VGA/VNC graphical console)

### VM Console Scope and Restart (#1207)

The WebUI console is **serial-only**. It uses xterm.js over the agent console
WebSocket to the VM serial/console stream and does not provide VNC, SPICE, VGA,
framebuffer capture, or any other graphical display console. Graphical
VGA/display is unsupported by pinned Cloud Hypervisor v53 in this tree without a
separate display/VFIO architecture decision and qualification; it is explicitly
out of scope and must not be advertised or implied by UI copy or capability
fields.

The console toolbar may expose an explicitly labeled **Restart instance**
control. It is a convenience entry point for the existing audited VM lifecycle
mutation (`mutateWithRefresh()`, `POST /v1/vms/mutate`, action `restart` →
`RebootVm`), with confirmation, existing role/power-state action gating,
success/failure/task outcome handling, and the same pending/task tracking as
the detail header action. Copy and tooltips must state that it is a VMM-level
restart (`RebootVm`), may interrupt a running guest, and is **not**
Ctrl-Alt-Del. The serial console never synthesizes or claims Ctrl-Alt-Del or
any keyboard reset sequence; sending bytes to a serial PTY is not equivalent to
guest keyboard reset input.

### VM Delete Semantics (#792)

A VM delete is a two-phase operation. While the `DeleteVm` task is in flight
the VM is still listed and shows `Deleting`. Once the task reaches terminal
`Succeeded`, the BFF hides the VM from every operator surface — `GET
/v1/vms/get` returns 404 and the VM is excluded from list, overview, metrics,
node, quota, template, and network-attachment counts — even though the
physical `vms` row is retained internally as an idempotency/audit tombstone.
A delete that terminally `Failed` stays visible as `Failed` so the operator can
inspect and retry. Deleting a VM detaches but does not delete its volumes: the
volume rows and backing files remain, and an explicit `volume delete` is still
the destructive action.

### Volume Delete Semantics (#887)

A volume delete is two-phase, like a VM delete. While the `DeleteVolume` task
is in flight the volume is still listed and shows `Deleting`. Once the task
reaches terminal `Succeeded`, the BFF hides the volume from
`POST /v1/volumes` and `POST /v1/volumes/get` returns 404, even though the
physical `volumes` row is retained as an internal idempotency/audit
tombstone (task history stays anchored, and a direct API request can replay a
recorded outcome only by repeating the original `expected_generation`). A
delete that is still in flight or that terminally `Failed` stays visible for
inspection and remediation, but a repeated terminal delete does not dispatch
again. Only the identical direct-API payload replays the recorded
`Succeeded`/`Failed`; `chvctl` re-reads the bumped generation, so after
failure its rerun gets 409 `CONFLICT`, and after success the get returns 404.
An explicit retry path remains tracked in #522.
`live_volumes` is the shared view that owns this predicate; the quota
projection already stops counting a `'Deleting'` volume at accept time.

### List Cache Eventual Consistency

The BFF list endpoints are cached briefly (5 seconds in production). BFF
mutations invalidate the relevant prefixes immediately, but a state transition
written by the control-plane orchestrator — for example a `DeleteVolume` or
`DeleteVm` operation reaching terminal `Succeeded` — cannot invalidate the
process-local cache. A list read therefore can keep serving a stale
`Deleting` row for up to the TTL after the orchestrator completes the delete.
Get/detail routes are not cached and observe the new state immediately; the
next list read after the TTL is current. This is bounded eventual consistency,
not a correctness claim of immediate list convergence.

### Add Host Enrollment Flow (#1350)

The `/nodes` inventory exposes an admin-only **Add host** action backed by the
BFF enrollment routes. The action is enabled only when the stored role is
`admin` and `GET /v1/nodes/enrollment-capabilities` reports ready; otherwise it
renders disabled with an explicit role or capability/unavailable-reason hint
(server-side authorization still enforces admin, CSRF, and
`must_change_password=false`).

The modal is staged: identity (`node_id`, optional display name, required
canonical unicast management IP) -> explicit issue confirmation -> one-time
join bundle download -> pending verification/waiting. The bundle is held only
in memory, never rendered as key/token fields, never persisted to
localStorage/sessionStorage/logs/toasts/URLs, and cleared on close, unmount,
route navigation, or session reset; Blob object URLs are revoked immediately
after download. Pending invitations are listed separately from enrolled node
counts and detail routes, poll their non-secret status with backoff, stop on
terminal/close/unmount/error, and invalidate `nodes:` caches through
`mutateWithRefresh()` when consumed or cancelled. Administrative cancellation
requires a confirmation dialog and is admin-only.

CLI enrollment (`chvctl node join-token create|list|revoke`) shares the same
BFF service contracts. Joined nodes start with the legacy console listener
disabled (`console_enabled = false`) and no `jwt.secret`, and fail closed with
typed `CONSOLE_UNAVAILABLE` and no `console.rpc-v1` advertisement until the
operator configures `[secrets] console_ticket_verify_key_path` for the hardened
managed RPC path (ADR-029 §6.1).

## State Architecture

### Single Source of Truth

`liveState` (`#lib/stores/live-state.svelte.ts`) is the single source of truth for:
- Inventory state (`nodes`, `vms`, `inventoryLoading`)
- API cache (`cachedFetch`, `invalidateCachePattern`)
- Mutation-driven refresh (`invalidateAndRefresh`)

### Mutation Pattern (REQUIRED)

```svelte
<script>
  import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';

  async function handleDelete(vmId: string) {
    await mutateWithRefresh(
      () => deleteVm({ vm_id: vmId }, token),
      { patterns: ['vms:'], successMessage: 'VM deleted' }
    );
  }
</script>
```

**Forbidden:**
- Importing `refreshAll` from `$app/navigation` in page components
- Importing `invalidatePattern` from `#lib/stores/api-cache.svelte.ts`
- Calling `refreshAll()` or `invalidatePattern()` directly

### Real-Time Sync

`taskStream` (`#lib/stores/task-stream.svelte.ts`) connects to `/v1/tasks/stream` via fetch-based SSE and calls `liveState.handleTaskCompleted()` for every terminal task. This updates the sidebar and page state without user interaction.

### Control-Plane Replication Sync (Proposed — ADR-051/E14, Design-Only)

Not implemented. ADR-051/E14 proposes a read-only sync indicator sourced from
the server-owned `GET /v1/control-plane/sync` state: `disabled` (gate off),
`local_only` (gate on, no eligible peer), and `in_sync`, `syncing`,
`degraded`, or `restore_required`. `in_sync` is shown only after a fresh
durable ack of the current committed position; the browser never reads SQLite
directly, restart resets to `syncing`, and separate S3 state
(`disabled`, `pending`, `in_sync`, `degraded`, `required_failed`) is displayed
without altering the peer replication state. Exact fields and validation are in
[`chv-control-plane-replication-v1`](../contracts/chv-control-plane-replication-v1.md).

### Fallback

If the SSE stream fails (401, network error), `taskStream` falls back to POST polling every 10s.

## Failure Behavior

- **BFF unreachable** — pages show loading skeletons; sidebar shows "Reconnecting" status
- **Mutation fails** — `mutateWithRefresh()` shows toast error and does NOT refresh state
- **Stream disconnects** — exponential backoff reconnect (1s → 30s max)
- **Token expires** — stream stops retrying; user must re-login

## Testing

- Unit tests for `liveState`, `taskStream`, and `mutateWithRefresh`
- Compliance tests that scan all `+page.svelte` files for forbidden patterns
- E2E tests for critical flows (create VM → see it in sidebar → delete VM → sidebar updates)

## References

- ADR-046: WebUI Task and State Model
- ADR-044: WebUI Architecture Boundary
- `ui/src/lib/stores/live-state.svelte.ts`
- `ui/src/lib/stores/task-stream.svelte.ts`
- `ui/src/lib/stores/mutation.svelte.ts`

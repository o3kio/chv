# WebUI Component Spec

## Scope

The SvelteKit frontend (`/ui`) that runs in the browser and communicates with the CHV control plane exclusively via the WebUI backend-for-frontend (BFF) HTTP API.

## Responsibilities

- Render resource inventory (VMs, nodes, networks, volumes, images, templates)
- Execute lifecycle actions (create, start, stop, delete, migrate, etc.)
- Display real-time task status and operation history
- Provide VM console access (VNC/serial via WebSocket)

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
physical `volumes` row is retained as an internal idempotency/audit tombstone
(a retried delete still replays its recorded outcome, and task history stays
anchored). A delete that is still in flight or that terminally `Failed` stays
visible so the operator can inspect it and retry. `live_volumes` is the shared
view that owns this predicate; the quota projection already stops counting a
`'Deleting'` volume at accept time.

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

- ADR-004-WebUI: WebUI Task and State Model
- ADR-002-WebUI: WebUI Architecture Boundary
- `ui/src/lib/stores/live-state.svelte.ts`
- `ui/src/lib/stores/task-stream.svelte.ts`
- `ui/src/lib/stores/mutation.svelte.ts`

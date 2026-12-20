/**
 * Session-scoped client state clearing.
 *
 * Task rows, operation outcomes, live task streams, inventory/caches, search,
 * selection, palette, and architecture detail/designer state belong to the
 * authenticated account. They must
 * be dropped on logout, session expiry, 401/403 responses, and account
 * switches so data from one account can never remain visible to the next or
 * be repopulated by a late in-flight request.
 *
 * Every session-scoped store registers a synchronous reset listener in the
 * dependency-free `session-reset` registry. Importing the store modules here
 * guarantees their listeners are installed before notifying.
 */
import { notifySessionReset } from './session-reset.ts';
import './architecture-canvas-store.svelte.ts';
import './architecture-drift-store.svelte.ts';
import './architecture-netbox-store.svelte.ts';
import './architecture-runs-store.svelte.ts';
import './commandPalette.svelte.ts';
import './dashboard.svelte.ts';
import './dashboard-triage.svelte.ts';
import './live-state.svelte.ts';
import './operation-outcome.svelte.ts';
import './search.svelte.ts';
import './selection.svelte.ts';
import './task-stream.svelte.ts';
import './task-tray.svelte.ts';

export function clearSessionStores(): void {
	notifySessionReset();
}

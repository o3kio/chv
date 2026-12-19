/**
 * Session-scoped client state clearing.
 *
 * Task rows and operation outcomes belong to the authenticated account. They
 * must be dropped on logout, session expiry, and 401/403 responses so data from
 * one account can never remain visible to the next or be repopulated by a late
 * in-flight refresh.
 */
import { taskTray } from './task-tray.svelte.ts';
import { operationOutcomes } from './operation-outcome.svelte.ts';

export function clearSessionStores(): void {
	taskTray.reset();
	operationOutcomes.clear();
}

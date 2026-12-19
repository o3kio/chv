import { clearSessionStores } from '#lib/stores/session-state.ts';

/**
 * Clear non-credential, account-scoped UI state when a session ends or a
 * different account signs in. Inventory, cached API responses, inspector
 * selection, recent searches, task tray/outcomes, and the live task stream
 * must never leak from a previous account into the shell.
 */
export async function clearSessionScopedState(): Promise<void> {
	clearSessionStores();
}

import { closeCommandPalette } from '#lib/stores/commandPalette.svelte.ts';
import { resetSearchSession } from '#lib/stores/search.svelte.ts';

/**
 * Clear non-credential, account-scoped UI state when a session ends or a
 * different account signs in. Inventory and recent searches must never leak
 * from a previous account into the unified palette.
 */
export async function clearSessionScopedState(): Promise<void> {
	closeCommandPalette();
	resetSearchSession();
	try {
		const { liveState } = await import('#lib/stores/live-state.svelte.ts');
		liveState.resetInventory();
	} catch {
		// Best-effort: callers still clear the session hint and redirect.
	}
}

import { closeCommandPalette } from '#lib/stores/commandPalette.svelte.ts';
import { resetSearchSession } from '#lib/stores/search.svelte.ts';
import { selection } from '#lib/stores/selection.svelte.ts';

/**
 * Clear non-credential, account-scoped UI state when a session ends or a
 * different account signs in. Inventory, cached API responses, inspector
 * selection, and recent searches must never leak from a previous account into
 * the unified palette or shell.
 */
export async function clearSessionScopedState(): Promise<void> {
	closeCommandPalette();
	resetSearchSession();
	selection.clear();
	try {
		const [{ dashboard }, { liveState }] = await Promise.all([
			import('#lib/stores/dashboard.svelte.ts'),
			import('#lib/stores/live-state.svelte.ts')
		]);
		dashboard.reset();
		liveState.resetInventory();
	} catch {
		// Best-effort: callers still clear the session hint and redirect.
	}
}

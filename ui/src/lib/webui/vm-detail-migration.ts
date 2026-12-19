import { goto } from '$app/navigation';
import { page } from '$app/state';

/**
 * Remove the deep-link `?migrate=1` flag with a same-route SvelteKit replace
 * navigation. Non-shallow goto keeps `page.url` and SvelteKit history metadata
 * in sync for later same-document popstate navigations, while `reset: false`
 * preserves focus/scroll and `state` keeps page state intact.
 */
export async function clearMigrateQuery(): Promise<void> {
	if (!page.url.searchParams.has('migrate')) return;
	const url = new URL(page.url.href);
	url.searchParams.delete('migrate');
	await goto(url, {
		replace: true,
		reset: false,
		state: page.state
	});
}

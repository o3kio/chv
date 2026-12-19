import { goto } from '$app/navigation';
import { page } from '$app/state';

/**
 * Remove the deep-link `?migrate=1` flag with a shallow SvelteKit replace so
 * page state stays intact and the router URL does not drift from history.
 */
export async function clearMigrateQuery(): Promise<void> {
	if (!page.url.searchParams.has('migrate')) return;
	const url = new URL(page.url.href);
	url.searchParams.delete('migrate');
	await goto(url, {
		replace: true,
		shallow: true,
		reset: false,
		state: page.state
	});
}

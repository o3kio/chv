import { browser } from '$app/env';
import { getStoredToken } from '#lib/api/client.ts';
import { loadOverview } from '#lib/bff/overview.ts';
import { cachedFetch, LIST_TTL } from '#lib/stores/api-cache.svelte.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import {
	createOverview,
	toOverviewModel,
	type OverviewLoadMeta
} from '#lib/helpers/dashboard.ts';
import type { PageLoad } from './$types';

function overviewLoadMeta(): OverviewLoadMeta {
	const state = liveState.cacheStates.overview;
	return {
		lastSuccessAt: state?.lastSuccessAt ?? null,
		lastAttemptAt: state?.lastAttemptAt ?? null,
		stale: Boolean(state?.stale || state?.fallback),
		failed: Boolean(state?.failed),
		error: state?.lastError ?? null
	};
}

export const load: PageLoad = async ({ url }) => {
	// In static builds, avoid server-pass data fetches that can become HTML fallback responses.
	if (!browser) {
		return { overview: createOverview('loading') };
	}

	liveState.setActiveRouteKey('overview', url?.pathname ?? '/');
	const token = getStoredToken();

	try {
		// Route entry always revalidates immediately; cached overview data is
		// kept as the stale fallback when the refresh fails.
		const payload = await cachedFetch(
			'overview',
			() => loadOverview(token ?? undefined),
			LIST_TTL,
			{ force: true }
		);
		return { overview: toOverviewModel(payload), overviewMeta: overviewLoadMeta() };
	} catch (err) {
		return {
			overview: createOverview('error'),
			overviewMeta: {
				...overviewLoadMeta(),
				failed: true,
				error: err instanceof Error ? err.message : 'Overview unavailable'
			}
		};
	}
};

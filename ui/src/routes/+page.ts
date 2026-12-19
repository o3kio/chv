import { createOverview, type OverviewModel } from '#lib/helpers/dashboard.ts';
import type { PageLoad } from './$types';

/**
 * Universal loaders also run during SvelteKit hover preloading. The dashboard
 * must not fetch overview data or mutate cache/route state here; the mounted
 * page revalidates once through the dashboard store after actual navigation.
 */
export const load: PageLoad = async (): Promise<{ overview: OverviewModel }> => {
	return { overview: createOverview('loading') };
};

import { listVms } from '#lib/bff/vms.ts';
import { cachedFetch, LIST_TTL } from '#lib/stores/api-cache.svelte.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import type { ListVmsRequest, VmListItem } from '#lib/bff/types.ts';

export type VmsListModel = {
	items: VmListItem[];
	state: 'ready' | 'empty' | 'error';
	/** True when retained last-known rows are being shown after a failed refresh. */
	stale?: boolean;
	filters: {
		current: Record<string, string>;
		applied: Record<string, string>;
	};
	page: {
		page: number;
		pageSize: number;
		totalItems: number;
	};
};

export interface VmsLoadDeps {
	searchParams: URLSearchParams;
	token: string | undefined;
}

export async function buildVmsLoad({ searchParams, token }: VmsLoadDeps): Promise<VmsListModel> {
	const page = Math.max(1, parseInt(searchParams.get('page') ?? '1', 10));
	const page_size = 50;

	const filters: Record<string, string> = {};
	const currentFilters: Record<string, string> = {};

	const query = searchParams.get('query');
	if (query) {
		filters.query = query;
		currentFilters.query = query;
	}

	const powerState = searchParams.get('powerState');
	if (powerState && powerState !== 'all') {
		filters.powerState = powerState;
		currentFilters.powerState = powerState;
	}

	const health = searchParams.get('health');
	if (health && health !== 'all') {
		filters.health = health;
		currentFilters.health = health;
	}

	const req: ListVmsRequest = {
		page,
		page_size,
		filters
	};

	const cacheKey = `vms:list:${JSON.stringify(req)}`;
	liveState.setActiveRouteKey(cacheKey, '/vms');
	try {
		const res = await cachedFetch(
			cacheKey,
			() => listVms(req, token),
			LIST_TTL
		);
		const fetchedItems = res.items;
		const cacheState = liveState.cacheStates[cacheKey];

		return {
			items: fetchedItems,
			state: fetchedItems.length === 0 ? 'empty' : 'ready',
			stale: Boolean(cacheState?.stale || cacheState?.fallback),
			filters: {
				current: currentFilters,
				applied: res.filters.applied
			},
			page: {
				page: res.page.page,
				pageSize: res.page.page_size,
				totalItems: res.page.total_items
			}
		};
	} catch (err) {
		// eslint-disable-next-line no-console
		console.error('BFF listVms error:', err);
		return {
			items: [],
			state: 'error',
			filters: {
				current: currentFilters,
				applied: {}
			},
			page: {
				page,
				pageSize: page_size,
				totalItems: 0
			}
		};
	}
}

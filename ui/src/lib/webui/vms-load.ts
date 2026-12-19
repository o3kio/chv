import { listVms } from '#lib/bff/vms.ts';
import { cachedFetch, LIST_TTL } from '#lib/stores/api-cache.svelte.ts';
import { vmsListCacheKey, vmsListRequest } from './route-cache-key.ts';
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
	const req: ListVmsRequest = vmsListRequest(searchParams);
	const page = req.page;
	const page_size = req.page_size;
	const currentFilters = req.filters;
	const cacheKey = vmsListCacheKey(searchParams);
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

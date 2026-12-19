import { listVms } from '#lib/bff/vms.ts';
import { cachedFetch, LIST_TTL } from '#lib/stores/api-cache.svelte.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import type { ListSort, ListVmsRequest, ListVmsResponse, VmListItem } from '#lib/bff/types.ts';
import {
	emptyPageMeta,
	normalizePageMeta,
	normalizeResponseSort,
	type ListPageMeta
} from '#lib/webui/list-query.ts';
import {
	VM_DEFAULT_SORT,
	VM_FILTER_ALIASES,
	VM_FILTER_KEYS,
	VM_HEALTH_FILTERS,
	VM_POWER_STATES,
	VM_SORT_ALLOWLIST,
	vmsListCacheKeyForRequest,
	vmsListRequest
} from './route-cache-key.ts';

export {
	VM_DEFAULT_SORT,
	VM_FILTER_ALIASES,
	VM_FILTER_KEYS,
	VM_HEALTH_FILTERS,
	VM_POWER_STATES,
	VM_SORT_ALLOWLIST
};

export type VmsListModel = {
	items: VmListItem[];
	state: 'ready' | 'empty' | 'error';
	/** True when retained last-known rows are being shown after a failed refresh. */
	stale?: boolean;
	filters: {
		current: Record<string, string>;
		applied: Record<string, string>;
	};
	page: ListPageMeta;
	sort: ListSort;
};

export interface VmsLoadDeps {
	searchParams: URLSearchParams;
	token: string | undefined;
}

export async function buildVmsLoad({ searchParams, token }: VmsLoadDeps): Promise<VmsListModel> {
	const request = vmsListRequest(searchParams);
	const requestedPage = request.page;
	const pageSize = request.page_size;
	const currentFilters = request.filters;

	async function fetchPage(page: number): Promise<{ key: string; res: ListVmsResponse }> {
		const pageRequest: ListVmsRequest =
			page === request.page ? request : { ...request, page };
		const key = vmsListCacheKeyForRequest(pageRequest);
		const res = await cachedFetch(key, () => listVms(pageRequest, token), LIST_TTL);
		return { key, res };
	}

	try {
		let { key: activeKey, res } = await fetchPage(requestedPage);
		let meta = normalizePageMeta(res.page, requestedPage, pageSize);
		if (res.items.length === 0 && meta.totalItems > 0 && requestedPage > meta.totalPages) {
			const lastPage = meta.totalPages;
			({ key: activeKey, res } = await fetchPage(lastPage));
			meta = normalizePageMeta(res.page, lastPage, pageSize);
		}
		const cacheState = liveState.cacheStates[activeKey];

		return {
			items: res.items,
			state: res.items.length === 0 ? 'empty' : 'ready',
			stale: Boolean(cacheState?.stale || cacheState?.fallback),
			filters: {
				current: currentFilters,
				applied: res.filters?.applied ?? {}
			},
			page: meta,
			sort: normalizeResponseSort(res.sort, VM_SORT_ALLOWLIST, request.sort ?? VM_DEFAULT_SORT)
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
			page: emptyPageMeta(requestedPage, pageSize),
			sort: request.sort ?? VM_DEFAULT_SORT
		};
	}
}

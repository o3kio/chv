import { listNodes } from '#lib/bff/nodes.ts';
import { cachedFetch, LIST_TTL } from '#lib/stores/api-cache.svelte.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import type { ListNodesRequest, ListNodesResponse, ListSort, NodeListItem } from '#lib/bff/types.ts';
import {
	emptyPageMeta,
	normalizePageMeta,
	normalizeResponseSort,
	type ListPageMeta
} from '#lib/webui/list-query.ts';
import {
	NODE_DEFAULT_SORT,
	NODE_FILTER_KEYS,
	NODE_SORT_ALLOWLIST,
	NODE_STATE_FILTERS,
	nodesListCacheKeyForRequest,
	nodesListRequest
} from './route-cache-key.ts';

export { NODE_DEFAULT_SORT, NODE_FILTER_KEYS, NODE_SORT_ALLOWLIST, NODE_STATE_FILTERS };

export type NodesListModel = {
	items: NodeListItem[];
	state: 'ready' | 'empty' | 'error';
	/** True when retained last-known rows are being shown after a failed refresh. */
	stale?: boolean;
	/** Client receive time of the supplied observation metadata. */
	metadata_received_at_ms?: number | null;
	filters: { current: Record<string, string>; applied: Record<string, string> };
	page: ListPageMeta;
	sort: ListSort;
};

export interface NodesLoadDeps {
	searchParams: URLSearchParams;
	token: string | undefined;
}

export async function buildNodesLoad({ searchParams, token }: NodesLoadDeps): Promise<NodesListModel> {
	const request = nodesListRequest(searchParams);
	const requestedPage = request.page;
	const pageSize = request.page_size;
	const current = request.filters;

	async function fetchPage(page: number): Promise<{ key: string; res: ListNodesResponse }> {
		const pageRequest: ListNodesRequest =
			page === request.page ? request : { ...request, page };
		const key = nodesListCacheKeyForRequest(pageRequest);
		const res = await cachedFetch(key, () => listNodes(pageRequest, token), LIST_TTL);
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
		const metadataReceivedAtMs = cacheState?.lastSuccessAt ?? Date.now();

		return {
			items: res.items,
			state: res.items.length === 0 ? 'empty' : 'ready',
			stale: Boolean(cacheState?.stale || cacheState?.fallback),
			metadata_received_at_ms: metadataReceivedAtMs,
			filters: {
				current,
				applied: res.filters?.applied ?? {}
			},
			page: meta,
			sort: normalizeResponseSort(res.sort, NODE_SORT_ALLOWLIST, request.sort ?? NODE_DEFAULT_SORT)
		};
	} catch (err) {
		// eslint-disable-next-line no-console
		console.error('BFF listNodes error:', err);
		return {
			items: [],
			state: 'error',
			filters: { current, applied: {} },
			page: emptyPageMeta(requestedPage, pageSize),
			sort: request.sort ?? NODE_DEFAULT_SORT
		};
	}
}

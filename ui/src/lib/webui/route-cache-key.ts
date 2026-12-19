import type { ListNodesRequest, ListVmsRequest } from '#lib/bff/types.ts';

export const LIST_PAGE_SIZE = 50;

/** Build the exact nodes-list request encoded by the nodes route cache key. */
export function nodesListRequest(searchParams: URLSearchParams): ListNodesRequest {
	const page = Math.max(1, parseInt(searchParams.get('page') ?? '1', 10) || 1);
	const filters: Record<string, string> = {};
	const query = searchParams.get('query');
	const state = searchParams.get('state');
	const maintenance = searchParams.get('maintenance');
	if (query) filters.query = query;
	if (state) filters.state = state;
	if (maintenance) filters.maintenance = maintenance;
	return { page, page_size: LIST_PAGE_SIZE, filters };
}

export function nodesListCacheKey(searchParams: URLSearchParams): string {
	return `nodes:list:${JSON.stringify(nodesListRequest(searchParams))}`;
}

/** Build the exact VMs-list request encoded by the VMs route cache key. */
export function vmsListRequest(searchParams: URLSearchParams): ListVmsRequest {
	const page = Math.max(1, parseInt(searchParams.get('page') ?? '1', 10));
	const filters: Record<string, string> = {};
	const query = searchParams.get('query');
	const powerState = searchParams.get('powerState');
	const health = searchParams.get('health');
	if (query) filters.query = query;
	if (powerState && powerState !== 'all') filters.powerState = powerState;
	if (health && health !== 'all') filters.health = health;
	return { page, page_size: LIST_PAGE_SIZE, filters };
}

export function vmsListCacheKey(searchParams: URLSearchParams): string {
	return `vms:list:${JSON.stringify(vmsListRequest(searchParams))}`;
}

function decodePathSegment(segment: string): string {
	try {
		return decodeURIComponent(segment);
	} catch {
		return segment;
	}
}

/**
 * Resolve the exact cache key loaded by the active route from the committed
 * browser URL. This runs from post-navigation layout state, never from a
 * preloadable universal loader, so hover preloading cannot steal the active
 * route key or prune the current route's failure record.
 */
export function activeRouteCacheKey(
	pathname: string,
	searchParams: URLSearchParams
): string | null {
	const normalized =
		pathname && pathname !== '/'
			? pathname.replace(/\/+$/, '')
			: pathname === '/'
				? '/'
				: '';
	if (!normalized) return null;
	if (normalized === '/' || normalized === '/overview') return 'overview';
	if (normalized === '/nodes') return nodesListCacheKey(searchParams);
	if (normalized === '/vms') return vmsListCacheKey(searchParams);
	if (normalized === '/networks') return 'networks:list';
	const nodeDetail = normalized.match(/^\/nodes\/([^/]+)$/);
	if (nodeDetail) return `nodes:detail:${decodePathSegment(nodeDetail[1])}`;
	const vmDetail = normalized.match(/^\/vms\/([^/]+)$/);
	if (vmDetail) return `vms:detail:${decodePathSegment(vmDetail[1])}`;
	const networkDetail = normalized.match(/^\/networks\/([^/]+)$/);
	if (networkDetail) return `networks:detail:${decodePathSegment(networkDetail[1])}`;
	return null;
}

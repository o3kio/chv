import type { ListNodesRequest, ListSort, ListVmsRequest } from '#lib/bff/types.ts';
import {
	DEFAULT_PAGE_SIZE,
	normalizeAllowedToken,
	parseListSort,
	parsePageParam,
	parsePageSizeParam,
	type SortAllowlist
} from '#lib/webui/list-query.ts';

export const LIST_PAGE_SIZE = DEFAULT_PAGE_SIZE;

export const VM_POWER_STATES = [
	'running',
	'stopped',
	'paused',
	'crashed',
	'failed',
	'created',
	'deleted',
	'unknown'
] as const;

export const VM_HEALTH_FILTERS = [
	'healthy',
	'warning',
	'critical',
	'degraded',
	'failed',
	'unknown'
] as const;

export const VM_FILTER_KEYS = [
	'query',
	'powerState',
	'power_state',
	'health',
	'nodeId',
	'node_id',
	'label'
] as const;
export const VM_FILTER_ALIASES: Record<string, readonly string[]> = {
	powerState: ['power_state'],
	nodeId: ['node_id']
};

export const VM_DEFAULT_SORT: ListSort = { field: 'vm_id', direction: 'asc' };

export const VM_SORT_ALLOWLIST: SortAllowlist = {
	vm_id: 'asc',
	name: 'asc',
	node_id: 'asc',
	power_state: 'asc',
	health: 'asc',
	cpu: 'asc',
	memory: 'asc',
	volume_count: 'asc',
	nic_count: 'asc',
	last_task: 'asc'
};

export const NODE_STATE_FILTERS = [
	'HostReady',
	'StorageReady',
	'NetworkReady',
	'TenantReady',
	'Degraded',
	'Draining',
	'Maintenance',
	'Failed',
	'Unreachable',
	'Discovered',
	'Bootstrapping',
	'Unknown',
	'online',
	'offline',
	'error'
] as const;

export const NODE_FILTER_KEYS = ['query', 'state', 'maintenance'] as const;

export const NODE_DEFAULT_SORT: ListSort = { field: 'node_id', direction: 'asc' };

export const NODE_SORT_ALLOWLIST: SortAllowlist = {
	node_id: 'asc',
	name: 'asc',
	cluster: 'asc',
	state: 'asc',
	health: 'asc',
	cpu: 'asc',
	memory: 'asc',
	storage: 'asc',
	version: 'asc',
	maintenance: 'asc',
	active_tasks: 'asc',
	alerts: 'asc',
	hypervisor_capabilities: 'asc'
};

/** Build the exact nodes-list request matched by the nodes route cache key. */
export function nodesListRequest(searchParams: URLSearchParams): ListNodesRequest {
	const page = parsePageParam(searchParams.get('page'));
	const pageSize = parsePageSizeParam(
		searchParams.get('page_size') ?? searchParams.get('pageSize')
	);
	const sort = parseListSort(searchParams, NODE_SORT_ALLOWLIST, NODE_DEFAULT_SORT);

	const filters: Record<string, string> = {};
	const query = (searchParams.get('query') ?? '').trim();
	if (query) filters.query = query;

	const rawState = (searchParams.get('state') ?? '').trim();
	const normalizedState = rawState.toLowerCase() === 'ready' ? 'online' : rawState;
	const state = normalizeAllowedToken(normalizedState, NODE_STATE_FILTERS);
	if (state) filters.state = state;

	const maintenance = (searchParams.get('maintenance') ?? '').trim().toLowerCase();
	if (maintenance === 'true' || maintenance === 'false') {
		filters.maintenance = maintenance;
	}

	return { page, page_size: pageSize, filters, sort };
}

export function nodesListCacheKeyForRequest(request: ListNodesRequest): string {
	return `nodes:list:${JSON.stringify(request)}`;
}

export function nodesListCacheKey(searchParams: URLSearchParams): string {
	return nodesListCacheKeyForRequest(nodesListRequest(searchParams));
}

/** Build the exact VMs-list request matched by the VMs route cache key. */
export function vmsListRequest(searchParams: URLSearchParams): ListVmsRequest {
	const page = parsePageParam(searchParams.get('page'));
	const pageSize = parsePageSizeParam(
		searchParams.get('page_size') ?? searchParams.get('pageSize')
	);
	const sort = parseListSort(searchParams, VM_SORT_ALLOWLIST, VM_DEFAULT_SORT);

	const filters: Record<string, string> = {};
	const query = (searchParams.get('query') ?? '').trim();
	if (query) filters.query = query;

	const powerState = normalizeAllowedToken(
		searchParams.get('powerState') ?? searchParams.get('power_state'),
		VM_POWER_STATES
	);
	if (powerState) filters.powerState = powerState;

	const health = normalizeAllowedToken(searchParams.get('health'), VM_HEALTH_FILTERS);
	if (health) filters.health = health;

	const nodeId = (searchParams.get('nodeId') ?? searchParams.get('node_id') ?? '').trim();
	if (nodeId && nodeId.toLowerCase() !== 'all') filters.nodeId = nodeId;

	const label = (searchParams.get('label') ?? '').trim();
	if (label && label.toLowerCase() !== 'all') filters.label = label;

	return { page, page_size: pageSize, filters, sort };
}

export function vmsListCacheKeyForRequest(request: ListVmsRequest): string {
	return `vms:list:${JSON.stringify(request)}`;
}

export function vmsListCacheKey(searchParams: URLSearchParams): string {
	return vmsListCacheKeyForRequest(vmsListRequest(searchParams));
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

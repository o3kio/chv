import type { PageLoad } from './$types';
import { getStoredToken } from '#lib/api/client.ts';
import { listNetworks } from '#lib/bff/networks.ts';
import { cachedFetch, LIST_TTL } from '#lib/stores/api-cache.svelte.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';

export type NetworkListItem = {
	network_id: string;
	name: string;
	scope: string;
	health: string;
	attached_vms: number;
	exposure: 'private' | 'nat' | 'public';
	policy: string;
	last_task: string;
	alerts: number;
	dhcp_enabled: boolean;
	ipam_mode: string;
	is_default: boolean;
	vlan_id: number | null;
	uplink_iface: string | null;
	l2_segment_id: string | null;
	mtu: number;
	dhcp_mode: 'external' | 'chv' | 'none' | null;
	migratable: boolean;
	untagged: boolean;
	role: 'management' | 'migration' | 'storage' | 'tenant' | null;
};

export type NetworksListModel = {
	items: NetworkListItem[];
	state: 'ready' | 'empty' | 'error';
	errorMessage?: string;
	filters: { current: Record<string, string>; applied: Record<string, string> };
	page: { page: number; pageSize: number; totalItems: number };
};

function filterNetworks(items: NetworkListItem[], current: Record<string, string>): NetworkListItem[] {
	let result = [...items];
	const query = (current.query ?? '').toLowerCase();
	if (query) {
		result = result.filter((n) => n.name.toLowerCase().includes(query) || n.scope.toLowerCase().includes(query));
	}
	const health = current.health;
	if (health && health !== 'all') {
		result = result.filter((n) => n.health.toLowerCase() === health.toLowerCase());
	}
	const exposure = current.exposure;
	if (exposure && exposure !== 'all') {
		result = result.filter((n) => n.exposure === exposure);
	}
	return result;
}

export const load: PageLoad = async ({ url }) => {
	liveState.setActiveRouteKey('networks:list', url?.pathname ?? '/networks');
	const token = getStoredToken() ?? undefined;
	const page = Math.max(1, parseInt(url.searchParams.get('page') ?? '1', 10) || 1);
	const pageSize = 50;

	const current: Record<string, string> = {};
	const query = url.searchParams.get('query');
	const health = url.searchParams.get('health');
	const exposure = url.searchParams.get('exposure');

	if (query) current.query = query;
	if (health) current.health = health;
	if (exposure) current.exposure = exposure;

	try {
		const res = await cachedFetch(
			'networks:list',
			() => listNetworks(token),
			LIST_TTL
		);
		const fetchedItems = (res.items ?? []) as NetworkListItem[];

		const filtered = filterNetworks(fetchedItems, current);

		const model: NetworksListModel = {
			items: filtered,
			state: filtered.length === 0 ? 'empty' : 'ready',
			filters: { current, applied: res.filters?.applied ?? current },
			page: { page, pageSize, totalItems: res.page.total_items }
		};

		return { networks: model };
	} catch (err) {
		const message = err instanceof Error ? err.message : 'Failed to load networks';
		// eslint-disable-next-line no-console
		console.error('[networks-loader]', message, err);
		const model: NetworksListModel = {
			items: [],
			state: 'error',
			errorMessage: message,
			filters: { current, applied: {} },
			page: { page, pageSize, totalItems: 0 }
		};
		return { networks: model };
	}
};

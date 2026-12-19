import type { PageLoad } from './$types';
import { getStoredToken } from '#lib/api/client.ts';
import { error } from '@sveltejs/kit';
import { getNetwork } from '#lib/bff/networks.ts';
import { cachedFetch, DETAIL_TTL } from '#lib/stores/api-cache.svelte.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';

export type NetworkDetailModel = {
	network_id: string;
	name: string;
	scope: string;
	health: string;
	exposure: 'private' | 'nat' | 'public';
	policy: string;
	cidr: string;
	gateway: string;
	dhcp_enabled: boolean;
	ipam_mode: string;
	is_default: boolean;
	vlan_id: number | null;
	uplink_iface: string | null;
	uplink: string | null;
	l2_segment_id: string | null;
	mtu: number;
	dhcp_mode: 'external' | 'chv' | 'none' | null;
	migratable: boolean;
	untagged: boolean;
	role: 'management' | 'migration' | 'storage' | 'tenant' | null;
	attached_vms: Array<{
		vm_id: string;
		display_name: string;
		runtime_status: string;
		ip_address?: string;
		mac_address?: string;
	}>;
	created_at: string;
	last_task: string;
	alerts: number;
	state: 'ready' | 'error';
	title?: string;
	description?: string;
};

export const load: PageLoad = async ({ params, url }) => {
	const token = getStoredToken() ?? undefined;
	const cacheKey = `networks:detail:${params.id}`;
	liveState.setActiveRouteKey(cacheKey, url?.pathname ?? `/networks/${params.id}`);

	try {
		const res = await cachedFetch(
			cacheKey,
			() => getNetwork(params.id, token),
			DETAIL_TTL
		);
		const detail = res.detail as NetworkDetailModel | null;
		if (!detail) {
			error(404, 'Network not found');
		}
		return { detail };
	} catch (err) {
		// eslint-disable-next-line no-console
		console.error('BFF getNetwork error:', err);
		const detail: NetworkDetailModel = {
			network_id: params.id,
			name: '',
			scope: '',
			health: '',
			exposure: 'private',
			policy: '',
			cidr: '',
			gateway: '',
			dhcp_enabled: false,
			ipam_mode: '',
			is_default: false,
			vlan_id: null,
			uplink_iface: null,
			uplink: null,
			l2_segment_id: null,
			mtu: 1500,
			dhcp_mode: null,
			migratable: false,
			untagged: false,
			role: null,
			attached_vms: [],
			created_at: '',
			last_task: '',
			alerts: 0,
			state: 'error',
			title: 'Failed to load network',
			description: err instanceof Error ? err.message : 'Unknown error'
		};
		return { detail };
	}
};

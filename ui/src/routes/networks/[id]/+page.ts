import type { PageLoad } from './$types';
import { getStoredToken } from '#lib/api/client.ts';
import { error } from '@sveltejs/kit';
import { getNetwork } from '#lib/bff/networks.ts';
import { cachedFetch, DETAIL_TTL } from '#lib/stores/api-cache.svelte.ts';
import type { NetworkDetailModel as BffNetworkDetailModel } from '#lib/bff/types.ts';
import { resolveDetailTab } from '#lib/webui/detail-presentation.ts';
import {
	VALID_NETWORK_TABS,
	buildNetworkSections
} from '#lib/webui/network-detail-view.ts';
import type { NetworkDetailModel } from '#lib/webui/network-detail-model.ts';

export type { NetworkDetailModel } from '#lib/webui/network-detail-model.ts';

function withPageState(
	detail: Omit<NetworkDetailModel, 'currentTab' | 'sections'>,
	currentTab: string
): NetworkDetailModel {
	return {
		...detail,
		currentTab,
		sections: buildNetworkSections(detail.attached_vms.length, Boolean(detail.last_task))
	};
}

export const load: PageLoad = async ({ params, url }) => {
	const token = getStoredToken() ?? undefined;
	const currentTab = resolveDetailTab(url.searchParams.get('tab'), VALID_NETWORK_TABS);
	const cacheKey = `networks:detail:${params.id}`;

	try {
		const res = await cachedFetch(
			cacheKey,
			() => getNetwork(params.id, token),
			DETAIL_TTL
		);
		const detail = res.detail as unknown as BffNetworkDetailModel | null;
		if (!detail) {
			error(404, 'Network not found');
		}
		return {
			detail: withPageState(
				{
					...detail,
					exposure: detail.exposure as NetworkDetailModel['exposure'],
					role: detail.role,
					state: 'ready'
				},
				currentTab
			)
		};
	} catch (err) {
		// eslint-disable-next-line no-console
		console.error('BFF getNetwork error:', err);
		const detail: Omit<NetworkDetailModel, 'currentTab' | 'sections'> = {
			network_id: params.id,
			name: '',
			network_class: null,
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
		return { detail: withPageState(detail, currentTab) };
	}
};

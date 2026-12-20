import type { PageLoad } from './$types';
import { getStoredToken } from '#lib/api/client.ts';
import { getNode } from '#lib/bff/nodes.ts';
import { cachedFetch, DETAIL_TTL } from '#lib/stores/api-cache.svelte.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import type { GetNodeResponse } from '#lib/bff/types.ts';
import { resolveDetailTab } from '#lib/webui/detail-presentation.ts';
import type { NodeDetailModel } from '#lib/webui/node-detail-model.ts';

export type { NodeDetailModel } from '#lib/webui/node-detail-model.ts';

const VALID_TABS = ['summary', 'configuration', 'monitoring', 'vms', 'tasks', 'events'] as const;

function buildSections(
	hostedCount: number,
	taskCount: number
): { id: string; label: string; count?: number }[] {
	return [
		{ id: 'summary', label: 'Summary' },
		{ id: 'configuration', label: 'Configuration' },
		{ id: 'monitoring', label: 'Monitoring' },
		{ id: 'vms', label: 'Instances', count: hostedCount },
		{ id: 'tasks', label: 'Tasks', count: taskCount },
		{ id: 'events', label: 'Events' }
	];
}

function mapDetail(
	res: GetNodeResponse | null,
	currentTab: string,
	fallbackId: string,
	receivedAtMs: number | null
): NodeDetailModel {
	if (!res || !res.summary) {
		return {
			state: 'error',
			currentTab,
			summary: {
				node_id: fallbackId,
				name: fallbackId,
				cluster: '',
				state: '',
				health: '',
				version: '',
				cpu: '',
				memory: '',
				storage: '',
				network: '',
				maintenance: undefined,
				scheduling: undefined,
				metadata_received_at_ms: null
			},
			sections: buildSections(0, 0),
			hosted_vms: [],
			recent_tasks: [],
			configuration: [{ label: 'Host ID', value: fallbackId }]
		};
	}

	const summary = res.summary;
	const hostedVms = res.hostedVms ?? [];
	const recentTasks = res.recentTasks ?? [];
	return {
		state: res.state ?? 'ready',
		currentTab,
		summary: {
			node_id: summary.node_id,
			name: summary.name,
			cluster: summary.cluster,
			state: summary.state,
			health: summary.health,
			version: summary.version,
			cpu: summary.cpu,
			memory: summary.memory,
			storage: summary.storage,
			network: summary.network,
			maintenance: typeof summary.maintenance === 'boolean' ? summary.maintenance : undefined,
			scheduling: summary.scheduling,
			uptime: summary.uptime,
			last_checkin: summary.last_checkin,
			hypervisor_capabilities: summary.hypervisor_capabilities,
			placement: summary.placement,
			metadata_received_at_ms: receivedAtMs
		},
		sections: buildSections(hostedVms.length, recentTasks.length),
		hosted_vms: hostedVms,
		recent_tasks: recentTasks,
		configuration: res.configuration ?? [
			{ label: 'Host ID', value: summary.node_id },
			{ label: 'Version', value: summary.version },
			{ label: 'CPU capacity', value: summary.cpu },
			{ label: 'Memory capacity', value: summary.memory }
		]
	};
}

export const load: PageLoad = async ({ params, url }) => {
	const token = getStoredToken() ?? undefined;
	const currentTab = resolveDetailTab(url.searchParams.get('tab'), VALID_TABS);
	const cacheKey = `nodes:detail:${params.id}`;
	try {
		const res = await cachedFetch(
			cacheKey,
			() => getNode({ node_id: params.id }, token),
			DETAIL_TTL
		);
		const receivedAtMs = liveState.cacheStates[cacheKey]?.lastSuccessAt ?? Date.now();
		const detail = mapDetail(res, currentTab, params.id, receivedAtMs);
		return { detail, requestedNodeId: params.id };
	} catch {
		const detail = mapDetail(null, currentTab, params.id, null);
		return { detail, requestedNodeId: params.id };
	}
};

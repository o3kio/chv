import type { PageLoad } from './$types';
import { getStoredToken } from '#lib/api/client.ts';
import { getNode } from '#lib/bff/nodes.ts';
import { cachedFetch, DETAIL_TTL } from '#lib/stores/api-cache.svelte.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import type { GetNodeResponse, NodePlacementProjection } from '#lib/bff/types.ts';

export type NodeDetailModel = {
	state: 'ready' | 'empty' | 'error';
	currentTab: string;
	summary: {
		node_id: string;
		name: string;
		cluster: string;
		state: string;
		health: string;
		version: string;
		cpu: string;
		memory: string;
		storage: string;
		network: string;
		maintenance: boolean;
		scheduling: boolean;
		uptime?: string;
		last_checkin?: string;
		hypervisor_capabilities?: string[];
		/** Supplied observation metadata; kept separate from fetch time. */
		placement?: NodePlacementProjection;
		/** Client receive time of the supplied observation metadata. */
		metadata_received_at_ms: number | null;
	};
	sections: { id: string; label: string; count?: number }[];
	hosted_vms: {
		vm_id: string;
		name: string;
		power_state: string;
		/** #799: CP desired projection (never an observation). */
		desired_power_state?: string;
		/** #799: real observation; null when unobserved. */
		observed_power_state?: string | null;
		/** #799: where `power_state` came from. */
		power_state_source?: 'observed' | 'authority' | 'desired' | 'unknown';
		health: string;
		cpu: string;
		memory: string;
	}[];
	recent_tasks: {
		task_id: string;
		status: string;
		summary: string;
		operation: string;
		started_unix_ms: number;
		error_code?: string | null;
		error_message?: string | null;
	}[];
	configuration: Array<{ label: string; value: string }>;
};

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
				maintenance: false,
				scheduling: false,
				metadata_received_at_ms: null
			},
			sections: [
				{ id: 'summary', label: 'Summary' },
				{ id: 'vms', label: 'Instances', count: 0 },
				{ id: 'tasks', label: 'Tasks', count: 0 },
				{ id: 'configuration', label: 'Configuration' }
			],
			hosted_vms: [],
			recent_tasks: [],
			configuration: [{ label: 'Host ID', value: fallbackId }]
		};
	}

	const summary = res.summary;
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
			maintenance: summary.maintenance ?? false,
			scheduling: summary.scheduling ?? false,
			uptime: summary.uptime,
			last_checkin: summary.last_checkin,
			hypervisor_capabilities: summary.hypervisor_capabilities,
			placement: summary.placement,
			metadata_received_at_ms: receivedAtMs
		},
		sections: res.sections ?? [
			{ id: 'summary', label: 'Summary' },
			{ id: 'vms', label: 'Instances', count: res.hostedVms?.length ?? 0 },
			{ id: 'tasks', label: 'Tasks', count: res.recentTasks?.length ?? 0 },
			{ id: 'configuration', label: 'Configuration' }
		],
		hosted_vms: res.hostedVms ?? [],
		recent_tasks: res.recentTasks ?? [],
		configuration: res.configuration ?? [
			{ label: 'Host ID', value: summary.node_id },
			{ label: 'Version', value: summary.version },
			{ label: 'CPU capacity', value: summary.cpu },
			{ label: 'Memory capacity', value: summary.memory },
			{ label: 'Storage backend', value: 'zfs' }
		]
	};
}

export const load: PageLoad = async ({ params, url }) => {
	const token = getStoredToken() ?? undefined;
	const currentTab = url.searchParams.get('tab') ?? 'summary';
	const cacheKey = `nodes:detail:${params.id}`;
	liveState.setActiveRouteKey(cacheKey, url?.pathname ?? `/nodes/${params.id}`);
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

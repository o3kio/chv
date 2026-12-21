import type { PageLoad } from './$types';
import { getStoredToken } from '#lib/api/client.ts';
import { getVm, getVmConsoleUrl } from '#lib/bff/vms.ts';
import { cachedFetch, DETAIL_TTL } from '#lib/stores/api-cache.svelte.ts';
import type { VmSummary } from '#lib/bff/types.ts';
import type { VmDetailModel } from '#lib/webui/vm-detail-model.ts';
import { powerPresentation } from '#lib/webui/vm-detail-power.ts';
import {
	resolveDetailTab,
	valueOrNotAvailable,
	valueOrNotObserved
} from '#lib/webui/detail-presentation.ts';

export type { VmDetailModel } from '#lib/webui/vm-detail-model.ts';

const VALID_TABS = ['summary', 'configuration', 'console', 'boot-log', 'metrics', 'tasks', 'events', 'snapshots'] as const;

function resolveTab(tab: string | null): string {
	return resolveDetailTab(tab, VALID_TABS);
}

function buildSections(summary: VmSummary | null): { id: string; label: string; count?: number }[] {
	const taskCount = summary?.recent_tasks?.length ?? 0;
	return [
		{ id: 'summary', label: 'Summary' },
		{ id: 'configuration', label: 'Configuration' },
		{ id: 'console', label: 'Console' },
		{ id: 'boot-log', label: 'Boot log' },
		{ id: 'metrics', label: 'Monitoring' },
		{ id: 'tasks', label: 'Tasks', count: taskCount },
		{ id: 'events', label: 'Events' },
		{ id: 'snapshots', label: 'Snapshots', count: summary?.snapshot_count ?? 0 }
	];
}

/// #799: qualify the reported power state so the CP projection is never
/// presented as an observation, matching the header/metrics/summary labels.
function qualifyPowerState(summary: VmSummary): string | undefined {
	const power = powerPresentation(summary);
	if (power.source === 'unknown' || power.value === null) return undefined;
	return power.label;
}

function buildConfiguration(
	summary: VmSummary
): Array<{ label: string; value: string; subtext?: string }> {
	return [
		{ label: 'Instance ID', ...valueOrNotAvailable(summary.vm_id, 'Instance ID was not supplied.') },
		{ label: 'Name', ...valueOrNotAvailable(summary.name, 'Instance name was not supplied.') },
		{
			label: 'Host ID',
			...valueOrNotAvailable(summary.node_id, 'Host placement was not supplied for this instance.')
		},
		{
			label: 'Power state',
			...valueOrNotObserved(
				qualifyPowerState(summary),
				'No agent observation of runtime power state was recorded.'
			)
		},
		{
			label: 'Desired power state',
			...valueOrNotAvailable(
				summary.desired_power_state,
				'No desired power state was supplied by the control plane.'
			)
		},
		{
			label: 'Desired generation',
			...valueOrNotAvailable(
				summary.desired_generation === undefined || summary.desired_generation === null
					? undefined
					: String(summary.desired_generation),
				'No desired-state generation was reported by the control plane.'
			)
		},
		{
			label: 'Observed power state',
			...valueOrNotObserved(
				summary.observed_power_state,
				'No agent observation of runtime power state was recorded.'
			)
		},
		{
			label: 'State source',
			...valueOrNotAvailable(
				summary.power_state_source,
				'The control plane did not report a state source.'
			)
		},
		{
			label: 'Health',
			...valueOrNotObserved(
				summary.health,
				'No health signal was supplied; health is not inferred from power state.'
			)
		},
		{ label: 'vCPUs', ...valueOrNotAvailable(summary.cpu, 'Configured vCPU allocation was not supplied.') },
		{
			label: 'Allocated memory',
			...valueOrNotAvailable(summary.memory, 'Configured memory allocation was not supplied.')
		}
	];
}

function buildDetailModel(summary: VmSummary | null, currentTab: string, consoleUrl?: string): VmDetailModel {
	if (!summary) {
		return {
			state: 'empty',
			currentTab,
			summary: {
				vm_id: '',
				name: '',
				node_id: '',
				power_state: '',
				desired_power_state: '',
				observed_power_state: null,
				power_state_source: 'unknown',
				health: '',
				cpu: '',
				memory: '',
				attached_volumes: [],
				attached_nics: []
			},
			sections: buildSections(null),
			recent_tasks: [],
			configuration: []
		};
	}

	return {
		state: 'ready',
		currentTab,
		summary: {
			vm_id: summary.vm_id,
			name: summary.name,
			node_id: summary.node_id,
			power_state: summary.power_state,
			desired_power_state: summary.desired_power_state,
			desired_generation: summary.desired_generation,
			observed_power_state: summary.observed_power_state,
			power_state_source: summary.power_state_source,
			health: summary.health,
			cpu: summary.cpu,
			memory: summary.memory,
			attached_volumes: summary.attached_volumes ?? [],
			attached_nics: summary.attached_nics ?? [],
			snapshot_count: summary.snapshot_count ?? 0
		},
		sections: buildSections(summary),
		recent_tasks: summary.recent_tasks ?? [],
		configuration: buildConfiguration(summary),
		consoleUrl
	};
}

export const load: PageLoad = async ({ params, url }) => {
	const token = getStoredToken() ?? undefined;
	const currentTab = resolveTab(url.searchParams.get('tab'));
	const cacheKey = `vms:detail:${params.id}`;
	try {
		const res = await cachedFetch(
			cacheKey,
			() => getVm({ vm_id: params.id }, token),
			DETAIL_TTL
		);
		let consoleUrl: string | undefined;
		if (currentTab === 'console') {
			try {
				const consoleRes = await getVmConsoleUrl(params.id, token);
				consoleUrl = consoleRes.url;
			} catch (e) {
				console.warn('Failed to fetch console URL:', e);
			}
		}
		const detail = buildDetailModel(res.summary ?? null, currentTab, consoleUrl);
		return { detail, requestedVmId: params.id };
	} catch (err) {
		const message = err instanceof Error ? err.message : 'Failed to load instance details';
		console.error('[vm-detail-loader]', message, err);
		const detail: VmDetailModel = {
			state: 'error',
			currentTab,
			errorMessage: message,
			summary: {
				vm_id: params.id,
				name: '',
				node_id: '',
				power_state: '',
				desired_power_state: '',
				observed_power_state: null,
				power_state_source: 'unknown',
				health: '',
				cpu: '',
				memory: '',
				attached_volumes: [],
				attached_nics: []
			},
			sections: buildSections(null),
			recent_tasks: [],
			configuration: []
		};
		return { detail, requestedVmId: params.id };
	}
};

import type { PageLoad } from './$types';
import { getStoredToken } from '#lib/api/client.ts';
import { getVm, getVmConsoleUrl } from '#lib/bff/vms.ts';
import { cachedFetch, DETAIL_TTL } from '#lib/stores/api-cache.svelte.ts';
import type { VmDetailModel } from '#lib/webui/vm-detail-model.ts';
import {
	buildDetailModel,
	buildSections,
	classifyVmDetailLoadError
} from '#lib/webui/vm-detail-model.ts';
import { resolveDetailTab } from '#lib/webui/detail-presentation.ts';

export type { VmDetailModel } from '#lib/webui/vm-detail-model.ts';

const VALID_TABS = ['summary', 'hardware', 'console', 'boot-log', 'metrics', 'tasks', 'events', 'snapshots'] as const;

function resolveTab(tab: string | null): string {
	if (tab?.trim() === 'configuration') return 'hardware';
	return resolveDetailTab(tab, VALID_TABS);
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
		const failure = classifyVmDetailLoadError(err);
		console.error('[vm-detail-loader]', message, err);
		const detail: VmDetailModel = {
			state: 'error',
			currentTab,
			errorMessage: message,
			errorKind: failure.kind,
			errorStatus: failure.status,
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

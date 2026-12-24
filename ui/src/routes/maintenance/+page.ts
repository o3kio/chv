import type { PageLoad } from './$types';
import { getStoredToken } from '#lib/api/client.ts';
import { getMaintenance } from '#lib/bff/maintenance.ts';
import { listNodes } from '#lib/bff/nodes.ts';
import type { GetMaintenanceResponse, NodeListItem } from '#lib/bff/types.ts';

export const load: PageLoad = async () => {
	const token = getStoredToken() ?? undefined;
	const [maintenanceResult, hostsResult] = await Promise.allSettled([
		getMaintenance(token),
		listNodes({ page: 1, page_size: 200, filters: {} }, token)
	]);

	let maintenance: GetMaintenanceResponse = {
		windows: [],
		nodes: [],
		pending_actions: 0
	};
	let error = false;
	if (maintenanceResult.status === 'fulfilled') {
		maintenance = maintenanceResult.value;
	} else {
		console.error('BFF getMaintenance error:', maintenanceResult.reason);
		error = true;
	}

	let hosts: NodeListItem[] = [];
	let hostsError = false;
	if (hostsResult.status === 'fulfilled') {
		hosts = hostsResult.value.items ?? [];
	} else {
		console.error('BFF listNodes error:', hostsResult.reason);
		hostsError = true;
	}

	return { maintenance, error, hosts, hostsError };
};

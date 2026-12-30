import type { PageLoad } from './$types';
import { getStoredToken } from '#lib/api/client.ts';
import { buildNodesLoad, type NodesListModel } from '#lib/webui/nodes-load.ts';
import { buildNodeEnrollmentLoad, type NodeEnrollmentOverview } from '#lib/webui/node-enrollment-load.ts';

export type { NodesListModel, NodeEnrollmentOverview };

export const load: PageLoad = async ({ url }) => {
	const token = getStoredToken() ?? undefined;
	const [nodes, enrollment] = await Promise.all([
		buildNodesLoad({ searchParams: url.searchParams, token }),
		buildNodeEnrollmentLoad({ token })
	]);
	return { nodes, enrollment };
};

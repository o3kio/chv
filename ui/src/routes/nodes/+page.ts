import type { PageLoad } from './$types';
import { getStoredToken } from '#lib/api/client.ts';
import { buildNodesLoad, type NodesListModel } from '#lib/webui/nodes-load.ts';

export type { NodesListModel };

export const load: PageLoad = async ({ url }) => {
	const token = getStoredToken() ?? undefined;
	const nodes = await buildNodesLoad({ searchParams: url.searchParams, token });
	return { nodes };
};

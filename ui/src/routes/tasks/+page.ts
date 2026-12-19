import type { PageLoad } from './$types';
import { getStoredToken } from '#lib/api/client.ts';
import { buildTasksLoad, type TasksListModel } from '#lib/webui/tasks-load.ts';

export type { TasksListModel };

export const load: PageLoad = async ({ url }) => {
	const token = getStoredToken() ?? undefined;
	const tasks = await buildTasksLoad({ searchParams: url.searchParams, token });
	return { tasks };
};

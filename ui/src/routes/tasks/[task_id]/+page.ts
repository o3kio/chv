import type { PageLoad } from './$types';
import { getStoredToken } from '#lib/api/client.ts';
import { getTask } from '#lib/bff/tasks.ts';
import {
	classifyTaskLoadError,
	normalizeTaskGetResponse,
	type TaskDetail
} from '#lib/webui/task-detail.ts';

export type TaskDetailPageState = 'ready' | 'forbidden' | 'not_found' | 'unavailable';

export interface TaskDetailPageData {
	taskId: string;
	state: TaskDetailPageState;
	task: TaskDetail | null;
	title: string;
	description: string;
}

function errorState(taskId: string, error: unknown): TaskDetailPageData {
	const info = classifyTaskLoadError(error);
	return {
		taskId,
		state: info.state,
		task: null,
		title: info.title,
		description: info.description
	};
}

export const load: PageLoad = async ({ params }) => {
	const taskId = params.task_id?.trim() ?? '';
	if (!taskId) {
		return {
			taskId: '',
			state: 'not_found',
			task: null,
			title: 'Task not found',
			description: 'No task with this ID is available to this account.'
		} satisfies TaskDetailPageData;
	}

	try {
		const response = await getTask({ task_id: taskId }, getStoredToken() ?? undefined);
		const task = normalizeTaskGetResponse(response, taskId);
		if (!task) {
			return {
				taskId,
				state: 'unavailable',
				task: null,
				title: 'Task details unavailable',
				description: 'The control plane returned an invalid task response. Try again.'
			} satisfies TaskDetailPageData;
		}
		return {
			taskId,
			state: 'ready',
			task,
			title: `Task ${task.task_id}`,
			description: ''
		} satisfies TaskDetailPageData;
	} catch (error) {
		return errorState(taskId, error);
	}
};

import { bffFetch } from './client';
import { BFFEndpoints } from './endpoints';
import type {
	GetTaskRequest,
	GetTaskResponse,
	ListTasksRequest,
	ListTasksResponse
} from './types';

export async function listTasks(
	req: ListTasksRequest,
	token?: string
): Promise<ListTasksResponse> {
	return bffFetch<ListTasksResponse>(BFFEndpoints.listTasks, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

export async function getTask(req: GetTaskRequest, token?: string): Promise<GetTaskResponse> {
	return bffFetch<GetTaskResponse>(BFFEndpoints.getTask, {
		method: 'POST',
		body: JSON.stringify(req),
		token
	});
}

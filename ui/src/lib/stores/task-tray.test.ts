import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env', () => ({ browser: true }));
vi.mock('$app/env/public', () => ({ PUBLIC_CHV_API_BASE_URL: '' }));
vi.mock('$app/navigation', () => ({ goto: vi.fn(), refreshAll: vi.fn() }));
vi.mock('#lib/bff/tasks.ts', () => ({ listTasks: vi.fn(), getTask: vi.fn() }));

import { listTasks } from '#lib/bff/tasks.ts';
import type { ListTasksRequest, ListTasksResponse, TaskListItem } from '#lib/bff/types.ts';
import { createAPIClient, clearToken } from '#lib/api/client.ts';
import { bffFetch } from '#lib/bff/client.ts';
import { toast } from './toast.svelte.ts';
import { normalizeMutationResponse } from '#lib/webui/operation-outcome.ts';
import { taskTray } from './task-tray.svelte.ts';
import { operationOutcomes } from './operation-outcome.svelte.ts';
import { clearSessionStores } from './session-state.ts';
import { MAX_TRAY_TASKS } from '#lib/webui/task-tray-model.ts';

function task(overrides: Partial<TaskListItem> = {}): TaskListItem {
	return {
		task_id: 'task-1',
		status: 'Running',
		operation: 'CreateVm',
		resource_kind: 'vm',
		resource_id: 'vm-1',
		actor: 'admin',
		started_unix_ms: 1000,
		...overrides
	};
}

function response(
	items: TaskListItem[],
	totalItems = items.length,
	pageSize = MAX_TRAY_TASKS
): ListTasksResponse {
	return {
		items,
		page: {
			page: 1,
			page_size: pageSize,
			total_items: totalItems
		},
		filters: { applied: {} }
	};
}

function seedOutcome(operationId: string) {
	const context = {
		action: 'CreateVm',
		actionLabel: 'Create VM',
		targetKind: 'vm',
		targetId: 'vm-1',
		targetLabel: 'web-1',
		expectOperationReference: true
	};
	const normalized = normalizeMutationResponse(
		{ accepted: true, task_id: operationId, vm_id: 'vm-1' },
		context
	);
	return operationOutcomes.recordAccepted(context, normalized, { vm_id: 'vm-1' });
}

function jsonResponse(status: number, body: unknown): Response {
	return {
		ok: false,
		status,
		headers: new Headers({ 'content-type': 'application/json' }),
		json: async () => body
	} as Response;
}

describe('TaskTrayStore session and refresh behavior', () => {
	beforeEach(() => {
		vi.mocked(listTasks).mockReset();
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		vi.spyOn(toast, 'success').mockImplementation(() => {});
		taskTray.reset();
		operationOutcomes.clear();
		toast.clear();
	});

	afterEach(() => {
		vi.unstubAllGlobals();
		taskTray.reset();
		operationOutcomes.clear();
		toast.clear();
	});

	it('queries active tasks separately and reports truthful server totals', async () => {
		vi.mocked(listTasks).mockImplementation(async (req: ListTasksRequest) => {
			if (req.filters.window === 'active') {
				return response([task({ task_id: 'older-active', started_unix_ms: 10 })], 1);
			}
			if (req.filters.status === 'Failed') {
				return response(
					[
						task({
							task_id: 'failed-1',
							status: 'Failed',
							finished_unix_ms: 2000
						})
					],
					137
				);
			}
			throw new Error('tray must not issue an unfiltered task query');
		});

		await taskTray.refresh();

		const requests = vi.mocked(listTasks).mock.calls.map(([req]) => req);
		expect(requests).toHaveLength(2);
		expect(requests).toEqual(
			expect.arrayContaining([
				expect.objectContaining({
					page: 1,
					page_size: MAX_TRAY_TASKS,
					filters: { window: 'active' }
				}),
				expect.objectContaining({
					page: 1,
					page_size: MAX_TRAY_TASKS,
					filters: { status: 'Failed' }
				})
			])
		);
		expect(taskTray.active.map((item) => item.task_id)).toEqual(['older-active']);
		expect(taskTray.activeCount).toBe(1);
		expect(taskTray.recentFailures.map((item) => item.task_id)).toEqual(['failed-1']);
		// 137 failures exist on the server even though the bounded query returned one row.
		expect(taskTray.failureCount).toBe(137);
		expect(taskTray.updateState).toBe('ready');
	});

	it('clears task tray and operation outcomes on logout and ignores late responses', async () => {
		seedOutcome('op-before-logout');
		expect(operationOutcomes.entries).toHaveLength(1);

		let resolveActive!: (value: ListTasksResponse) => void;
		let resolveFailure!: (value: ListTasksResponse) => void;
		const signals: Array<AbortSignal | undefined> = [];
		vi.mocked(listTasks).mockImplementation(
			(req: ListTasksRequest, _token?: string, signal?: AbortSignal) => {
				signals.push(signal);
				return new Promise<ListTasksResponse>((resolve) => {
					if (req.filters.window === 'active') resolveActive = resolve;
					else resolveFailure = resolve;
				});
			}
		);

		const pending = taskTray.refresh();
		expect(listTasks).toHaveBeenCalledTimes(2);

		// Logout handlers call clearToken(), which clears hint cookies and both
		// account-scoped stores synchronously.
		clearToken();

		expect(taskTray.tasks).toEqual([]);
		expect(taskTray.activeCount).toBe(0);
		expect(taskTray.failureCount).toBe(0);
		expect(taskTray.updateState).toBe('idle');
		expect(operationOutcomes.entries).toHaveLength(0);
		expect(signals.length).toBe(2);
		expect(signals.every((signal) => signal?.aborted === true)).toBe(true);

		// Late resolution of the aborted/late refresh must not repopulate state.
		resolveActive(response([task({ task_id: 'late-active' })], 4));
		resolveFailure(response([task({ task_id: 'late-failed', status: 'Failed' })], 9));
		await pending;

		expect(taskTray.tasks).toEqual([]);
		expect(taskTray.active).toEqual([]);
		expect(taskTray.recentFailures).toEqual([]);
		expect(taskTray.activeCount).toBe(0);
		expect(taskTray.failureCount).toBe(0);
		expect(taskTray.updateState).toBe('idle');
	});

	it('clears both stores on account switch/login transition', () => {
		seedOutcome('op-account-a');
		taskTray.tasks = [task({ task_id: 'account-a-task' })];
		expect(taskTray.tasks).toHaveLength(1);
		expect(operationOutcomes.entries).toHaveLength(1);

		clearSessionStores();

		expect(taskTray.tasks).toEqual([]);
		expect(taskTray.activeCount).toBe(0);
		expect(operationOutcomes.entries).toHaveLength(0);
	});

	it.each([401, 403])(
		'clears both stores when a tray refresh fails with %i',
		async (status) => {
			vi.mocked(listTasks).mockResolvedValueOnce(
				response([task({ task_id: 'before-auth-failure' })], 1)
			);
			vi.mocked(listTasks).mockResolvedValueOnce(response([], 0));
			await taskTray.refresh();
			seedOutcome(`op-${status}`);
			expect(taskTray.active.length).toBeGreaterThan(0);
			expect(operationOutcomes.entries).toHaveLength(1);

			vi.mocked(listTasks).mockRejectedValue({
				status,
				code: 'DENIED',
				message: 'authentication failed'
			});
			await taskTray.refresh();

			expect(taskTray.tasks).toEqual([]);
			expect(taskTray.activeCount).toBe(0);
			expect(operationOutcomes.entries).toHaveLength(0);
			expect(taskTray.updateState).toBe('error');
		}
	);

	it.each([401, 403])(
		'clears both stores when a BFF request returns %i',
		async (status) => {
			const originalWindow = globalThis.window;
			try {
				vi.stubGlobal('window', undefined);
				seedOutcome(`op-bff-${status}`);
				taskTray.tasks = [task({ task_id: 'bff-task' })];
				vi.stubGlobal(
					'fetch',
					vi.fn().mockResolvedValue(
						jsonResponse(status, {
							message: 'denied',
							code: status === 403 ? 'FORBIDDEN' : 'UNAUTHORIZED'
						})
					)
				);

				await expect(bffFetch('/v1/tasks', { method: 'POST' })).rejects.toMatchObject({
					status
				});
			} finally {
				vi.stubGlobal('window', originalWindow);
			}

			expect(taskTray.tasks).toEqual([]);
			expect(operationOutcomes.entries).toHaveLength(0);
		}
	);

	it.each([401, 403])(
		'clears both stores when the API client request returns %i',
		async (status) => {
			seedOutcome(`op-api-${status}`);
			taskTray.tasks = [task({ task_id: 'api-task' })];
			vi.stubGlobal(
				'fetch',
				vi.fn().mockResolvedValue(jsonResponse(status, {
					error: { message: 'denied', code: 'FORBIDDEN' }
				}))
			);

			await expect(createAPIClient().listNodes()).rejects.toMatchObject({ status });

			expect(taskTray.tasks).toEqual([]);
			expect(operationOutcomes.entries).toHaveLength(0);
		}
	);
});

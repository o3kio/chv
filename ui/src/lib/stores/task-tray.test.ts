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
import { taskTray, TASK_TRAY_REFRESH_MS } from './task-tray.svelte.ts';
import { operationOutcomes } from './operation-outcome.svelte.ts';
import { clearSessionStores } from './session-state.ts';
import { notifySessionReset } from './session-reset.ts';
import { MAX_TRAY_TASKS, TASK_TRAY_FAILURE_STATUSES } from '#lib/webui/task-tray-model.ts';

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

	it('queries active tasks and every terminal failure status separately with truthful aggregate totals', async () => {
		const failureByStatus: Record<string, { rows: TaskListItem[]; total: number }> = {
			Failed: {
				rows: [task({ task_id: 'failed-1', status: 'Failed', finished_unix_ms: 2000 })],
				total: 137
			},
			Rejected: {
				rows: [task({ task_id: 'rejected-1', status: 'Rejected', finished_unix_ms: 3000 })],
				total: 5
			},
			Conflict: {
				rows: [task({ task_id: 'conflict-1', status: 'Conflict', finished_unix_ms: 2500 })],
				total: 4
			},
			Stale: {
				rows: [task({ task_id: 'stale-1', status: 'Stale', finished_unix_ms: 1500 })],
				total: 3
			}
		};
		vi.mocked(listTasks).mockImplementation(async (req: ListTasksRequest) => {
			if (req.filters.window === 'active') {
				return response([task({ task_id: 'older-active', started_unix_ms: 10 })], 1);
			}
			const failure = req.filters.status ? failureByStatus[req.filters.status] : undefined;
			if (failure) return response(failure.rows, failure.total);
			throw new Error('tray must not issue an unfiltered task query');
		});

		await taskTray.refresh();

		const requests = vi.mocked(listTasks).mock.calls.map(([req]) => req);
		expect(requests).toHaveLength(1 + TASK_TRAY_FAILURE_STATUSES.length);
		expect(requests).toEqual(
			expect.arrayContaining([
				expect.objectContaining({
					page: 1,
					page_size: MAX_TRAY_TASKS,
					filters: { window: 'active' }
				}),
				...TASK_TRAY_FAILURE_STATUSES.map((status) =>
					expect.objectContaining({
						page: 1,
						page_size: MAX_TRAY_TASKS,
						filters: { status }
					})
				)
			])
		);
		expect(taskTray.active.map((item) => item.task_id)).toEqual(['older-active']);
		expect(taskTray.activeCount).toBe(1);
		expect(taskTray.recentFailures.map((item) => item.task_id)).toEqual([
			'rejected-1',
			'conflict-1',
			'failed-1',
			'stale-1'
		]);
		// 137 + 5 + 4 + 3 failures exist on the server even though each bounded
		// query returned one row; the aggregate total stays truthful.
		expect(taskTray.failureCount).toBe(149);
		expect(taskTray.updateState).toBe('ready');
	});

	it('clears task tray and operation outcomes on logout and ignores late responses', async () => {
		seedOutcome('op-before-logout');
		expect(operationOutcomes.entries).toHaveLength(1);

		const pendingByFilter = new Map<string, (value: ListTasksResponse) => void>();
		const signals: Array<AbortSignal | undefined> = [];
		vi.mocked(listTasks).mockImplementation(
			(req: ListTasksRequest, _token?: string, signal?: AbortSignal) => {
				signals.push(signal);
				return new Promise<ListTasksResponse>((resolve) => {
					const key =
						req.filters.window === 'active' ? 'active' : (req.filters.status ?? 'unknown');
					pendingByFilter.set(key, resolve);
				});
			}
		);

		const pending = taskTray.refresh();
		expect(listTasks).toHaveBeenCalledTimes(5);
		expect(pendingByFilter.size).toBe(5);

		// Logout handlers call clearToken(), which clears hint cookies and both
		// account-scoped stores synchronously.
		clearToken();

		expect(taskTray.tasks).toEqual([]);
		expect(taskTray.activeCount).toBe(0);
		expect(taskTray.failureCount).toBe(0);
		expect(taskTray.updateState).toBe('idle');
		expect(operationOutcomes.entries).toHaveLength(0);
		expect(signals.length).toBe(5);
		expect(signals.every((signal) => signal?.aborted === true)).toBe(true);

		// Late resolution of the aborted/late refresh must not repopulate state.
		pendingByFilter.get('active')!(response([task({ task_id: 'late-active' })], 4));
		for (const status of TASK_TRAY_FAILURE_STATUSES) {
			pendingByFilter.get(status)!(
				response(
					[task({ task_id: `late-${status}`, status, finished_unix_ms: 9 })],
					9
				)
			);
		}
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
			vi.mocked(listTasks).mockImplementation(async (req: ListTasksRequest) =>
				req.filters.window === 'active'
					? response([task({ task_id: 'before-auth-failure' })], 1)
					: response([], 0)
			);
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

	it('keeps polling while the shell remains mounted after a session reset notification', async () => {
		vi.useFakeTimers();
		try {
			vi.mocked(listTasks).mockImplementation(async (req: ListTasksRequest) =>
				req.filters.window === 'active'
					? response([task({ task_id: 'active-1' })], 1)
					: response([], 0)
			);
			taskTray.start();
			await taskTray.refresh();
			expect(taskTray.active.map((item) => item.task_id)).toEqual(['active-1']);

			notifySessionReset({ sessionTerminated: false });
			expect(taskTray.tasks).toEqual([]);
			expect((taskTray as unknown as { refreshTimer: unknown }).refreshTimer).not.toBeNull();

			vi.mocked(listTasks).mockClear();
			await vi.advanceTimersByTimeAsync(TASK_TRAY_REFRESH_MS);
			expect(listTasks).toHaveBeenCalledTimes(5);
			expect(taskTray.active.map((item) => item.task_id)).toEqual(['active-1']);

			taskTray.stop();
			vi.mocked(listTasks).mockClear();
			await vi.advanceTimersByTimeAsync(TASK_TRAY_REFRESH_MS);
			expect(listTasks).not.toHaveBeenCalled();
		} finally {
			taskTray.stop();
			vi.useRealTimers();
		}
	});

	it('stops polling after a terminating session reset and ignores late responses', async () => {
		vi.useFakeTimers();
		try {
			vi.mocked(listTasks).mockImplementation(async (req: ListTasksRequest) =>
				req.filters.window === 'active'
					? response([task({ task_id: 'active-1' })], 1)
					: response([], 0)
			);
			taskTray.start();
			await taskTray.refresh();
			expect(taskTray.active).toHaveLength(1);

			notifySessionReset();
			expect(taskTray.tasks).toEqual([]);
			expect((taskTray as unknown as { refreshTimer: unknown }).refreshTimer).toBeNull();

			vi.mocked(listTasks).mockClear();
			await vi.advanceTimersByTimeAsync(TASK_TRAY_REFRESH_MS);
			expect(listTasks).not.toHaveBeenCalled();
		} finally {
			taskTray.stop();
			vi.useRealTimers();
		}
	});

	it('keeps polling after a 403 tray refresh and recovers on the next interval', async () => {
		vi.useFakeTimers();
		try {
			let denyNext = false;
			vi.mocked(listTasks).mockImplementation(async (req: ListTasksRequest) => {
				if (denyNext) throw { status: 403, code: 'FORBIDDEN', message: 'forbidden' };
				return req.filters.window === 'active'
					? response([task({ task_id: 'active-1' })], 1)
					: response([], 0);
			});
			taskTray.start();
			await taskTray.refresh();
			expect(taskTray.active).toHaveLength(1);

			denyNext = true;
			await vi.advanceTimersByTimeAsync(TASK_TRAY_REFRESH_MS);
			expect(taskTray.tasks).toEqual([]);
			expect(taskTray.updateState).toBe('error');
			expect((taskTray as unknown as { refreshTimer: unknown }).refreshTimer).not.toBeNull();

			denyNext = false;
			vi.mocked(listTasks).mockClear();
			await vi.advanceTimersByTimeAsync(TASK_TRAY_REFRESH_MS);
			expect(listTasks).toHaveBeenCalledTimes(5);
			expect(taskTray.active.map((item) => item.task_id)).toEqual(['active-1']);
			expect(taskTray.updateState).toBe('ready');
		} finally {
			taskTray.stop();
			vi.useRealTimers();
		}
	});

	it('shows error state for the real BFF 403 reset path and recovers on polling', async () => {
		vi.useFakeTimers();
		try {
			let denyNext = false;
			vi.stubGlobal(
				'fetch',
				vi.fn(async () =>
					jsonResponse(403, { message: 'forbidden', code: 'FORBIDDEN' })
				)
			);
			vi.mocked(listTasks).mockImplementation((req: ListTasksRequest) => {
				if (denyNext) {
					return bffFetch('/v1/tasks', {
						method: 'POST',
						body: JSON.stringify(req)
					});
				}
				return Promise.resolve(
					req.filters.window === 'active'
						? response([task({ task_id: 'active-1' })], 1)
						: response([], 0)
				);
			});

			taskTray.start();
			await taskTray.refresh();
			expect(taskTray.active.map((item) => item.task_id)).toEqual(['active-1']);
			seedOutcome('op-before-bff-403');
			expect(operationOutcomes.entries).toHaveLength(1);

			denyNext = true;
			await vi.advanceTimersByTimeAsync(TASK_TRAY_REFRESH_MS);
			// bffFetch called notifySessionReset() synchronously before throwing,
			// clearing tray + outcomes; the tray must still expose the intended
			// error state and keep its polling timer alive.
			expect(taskTray.tasks).toEqual([]);
			expect(operationOutcomes.entries).toHaveLength(0);
			expect(taskTray.updateState).toBe('error');
			expect((taskTray as unknown as { refreshTimer: unknown }).refreshTimer).not.toBeNull();

			denyNext = false;
			vi.mocked(listTasks).mockClear();
			await vi.advanceTimersByTimeAsync(TASK_TRAY_REFRESH_MS);
			expect(listTasks).toHaveBeenCalledTimes(5);
			expect(taskTray.active.map((item) => item.task_id)).toEqual(['active-1']);
			expect(taskTray.updateState).toBe('ready');
		} finally {
			taskTray.stop();
			vi.useRealTimers();
		}
	});

	it('keeps idle state when an explicit logout reset is followed by a late 403 rejection', async () => {
		let rejectRefresh!: (reason: unknown) => void;
		vi.mocked(listTasks).mockImplementation(
			() =>
				new Promise((_, reject) => {
					rejectRefresh = reject;
				})
		);
		const pending = taskTray.refresh();
		notifySessionReset();
		expect(taskTray.updateState).toBe('idle');
		rejectRefresh({ status: 403, code: 'FORBIDDEN', message: 'forbidden' });
		await pending;
		expect(taskTray.updateState).toBe('idle');
		expect(taskTray.tasks).toEqual([]);
	});

});

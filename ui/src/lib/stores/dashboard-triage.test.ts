import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({
	PUBLIC_CHV_API_BASE_URL: ''
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: () => 'test-token'
}));

vi.mock('#lib/stores/live-state.svelte.ts', () => ({
	liveState: { markAuthExpired: vi.fn() }
}));

vi.mock('#lib/bff/alerting.ts', () => ({
	listIncidents: vi.fn()
}));

vi.mock('#lib/bff/tasks.ts', () => ({
	listTasks: vi.fn()
}));

import { listIncidents, type Incident } from '#lib/bff/alerting.ts';
import { listTasks } from '#lib/bff/tasks.ts';
import type { TaskListItem } from '#lib/bff/types.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { dashboardTriage } from './dashboard-triage.svelte';

function incident(overrides: Partial<Incident> = {}): Incident {
	return {
		alert_id: 'alert-1',
		status: 'firing',
		severity: 'critical',
		rule_id: 'rule-node-cpu',
		rule_revision: 1,
		dedup_key: 'node-cpu:node-1',
		target_kind: 'node',
		target_id: 'node-1',
		node_id: 'node-1',
		message: 'Node CPU pressure',
		last_observed: '9 / 10 threads committed',
		opened_at: '2026-12-20T00:00:00Z',
		acknowledged_at: null,
		acknowledged_by: null,
		silenced_until_ms: null,
		silenced_by: null,
		pending_since_ms: null,
		first_occurrence_ms: null,
		last_occurrence_ms: null,
		evidence_from_ms: null,
		evidence_to_ms: null,
		resolved_at: null,
		...overrides
	};
}

function task(overrides: Partial<TaskListItem> = {}): TaskListItem {
	return {
		task_id: 'task-1',
		status: 'Failed',
		operation: 'CreateVm',
		resource_kind: 'vm',
		resource_id: 'vm-1',
		actor: 'admin',
		started_unix_ms: 1000,
		finished_unix_ms: 2000,
		error_code: 'PLACEMENT_FAILED',
		error_message: 'No schedulable host',
		...overrides
	};
}

function taskResponse(items: TaskListItem[], totalItems = items.length) {
	return {
		items,
		page: { page: 1, page_size: 50, total_items: totalItems },
		filters: { applied: {} }
	};
}

describe('DashboardTriageStore', () => {
	beforeEach(() => {
		dashboardTriage.reset();
		vi.mocked(listIncidents).mockReset();
		vi.mocked(listTasks).mockReset();
		vi.mocked(liveState.markAuthExpired).mockReset();
		vi.mocked(listTasks).mockResolvedValue(taskResponse([]));
	});

	it('fetches pending incidents and all failure task filters once per overview key', async () => {
		vi.mocked(listIncidents).mockResolvedValue({
			incidents: [
				incident({
					alert_id: 'pending-1',
					status: 'pending',
					message: 'Pending incident awaiting confirmation'
				})
			],
			total: 1
		});
		vi.mocked(listTasks).mockImplementation(async (req) => {
			if (req.filters.status === 'failed') {
				return taskResponse([task({ task_id: 'old-failed' })], 137);
			}
			if (req.filters.status === 'rejected') {
				return taskResponse([task({ task_id: 'rejected-1', status: 'Rejected' })]);
			}
			if (req.filters.status === 'conflict') {
				return taskResponse([task({ task_id: 'conflict-1', status: 'Conflict' })]);
			}
			throw new Error('unexpected task query');
		});

		dashboardTriage.sync('1000:0', false);
		await vi.waitFor(() => expect(dashboardTriage.incidentsState).toBe('ready'));
		await vi.waitFor(() => expect(dashboardTriage.failureTasksState).toBe('ready'));

		expect(listIncidents).toHaveBeenCalledTimes(1);
		expect(listIncidents).toHaveBeenCalledWith(
			{ include_resolved: false, limit: 100 },
			'test-token'
		);
		expect(listTasks).toHaveBeenCalledTimes(3);
		expect(vi.mocked(listTasks).mock.calls.map(([req]) => req.filters.status).sort()).toEqual([
			'conflict',
			'failed',
			'rejected'
		]);
		for (const [req] of vi.mocked(listTasks).mock.calls) {
			expect(req).toMatchObject({ page: 1, page_size: 50 });
		}
		expect(dashboardTriage.incidents.map((row) => row.alert_id)).toEqual(['pending-1']);
		expect(dashboardTriage.failureTasks.map((row) => row.task_id).sort()).toEqual([
			'conflict-1',
			'old-failed',
			'rejected-1'
		]);
		expect(dashboardTriage.failureTasksTotal).toBe(139);

		// The same overview authorization key must not issue duplicate requests.
		dashboardTriage.sync('1000:0', false);
		expect(listIncidents).toHaveBeenCalledTimes(1);
		expect(listTasks).toHaveBeenCalledTimes(3);

		// A new overview success key refreshes both sources once.
		vi.mocked(listTasks).mockResolvedValue(taskResponse([]));
		dashboardTriage.sync('2000:0', false);
		await vi.waitFor(() => expect(listIncidents).toHaveBeenCalledTimes(2));
		await vi.waitFor(() => expect(listTasks).toHaveBeenCalledTimes(6));
	});

	it('retains last successful incident rows and marks them stale when a refresh fails', async () => {
		vi.mocked(listIncidents).mockResolvedValueOnce({
			incidents: [incident({ alert_id: 'retained-1' })],
			total: 1
		});
		dashboardTriage.sync('1000:0', false);
		await vi.waitFor(() => expect(dashboardTriage.incidentsState).toBe('ready'));

		vi.mocked(listIncidents).mockRejectedValueOnce(new Error('monitoring offline'));
		dashboardTriage.sync('2000:0', false);
		await vi.waitFor(() => expect(dashboardTriage.incidentsState).toBe('error'));

		expect(dashboardTriage.incidents.map((row) => row.alert_id)).toEqual(['retained-1']);
		expect(dashboardTriage.incidentsStale).toBe(true);
		expect(dashboardTriage.incidentsLoaded).toBe(true);

		vi.mocked(listIncidents).mockResolvedValueOnce({
			incidents: [incident({ alert_id: 'recovered-1' })],
			total: 1
		});
		dashboardTriage.sync('3000:0', false);
		await vi.waitFor(() => expect(dashboardTriage.incidentsState).toBe('ready'));
		expect(dashboardTriage.incidents.map((row) => row.alert_id)).toEqual(['recovered-1']);
		expect(dashboardTriage.incidentsStale).toBe(false);
	});

	it('reports an initial incident failure without fabricating stale data', async () => {
		vi.mocked(listIncidents).mockRejectedValueOnce(new Error('monitoring offline'));
		dashboardTriage.sync('1000:0', false);
		await vi.waitFor(() => expect(dashboardTriage.incidentsState).toBe('error'));

		expect(dashboardTriage.incidents).toEqual([]);
		expect(dashboardTriage.incidentsTotal).toBe(0);
		expect(dashboardTriage.incidentsLoaded).toBe(false);
		expect(dashboardTriage.incidentsStale).toBe(false);
	});

	it('marks the session expired on a 401 incident response', async () => {
		vi.mocked(listIncidents).mockRejectedValueOnce(
			Object.assign(new Error('unauthorized'), { status: 401 })
		);
		vi.mocked(listTasks).mockRejectedValueOnce(
			Object.assign(new Error('unauthorized'), { status: 401 })
		);
		dashboardTriage.sync('1000:0', false);
		await vi.waitFor(() => expect(liveState.markAuthExpired).toHaveBeenCalled());
	});


	it('surfaces loading and all-status failure states when failure candidates are empty', async () => {
		const pending: Array<{
			status: string;
			resolve: (value: ReturnType<typeof taskResponse>) => void;
			reject: (reason: unknown) => void;
		}> = [];
		vi.mocked(listTasks).mockImplementation(
			(req) =>
				new Promise((resolve, reject) => {
					pending.push({
						status: String(req.filters.status),
						resolve,
						reject
					});
				})
		);
		dashboardTriage.sync('1000:0', false);
		await vi.waitFor(() => expect(pending).toHaveLength(3));
		expect(dashboardTriage.failureTasksState).toBe('loading');
		expect(dashboardTriage.failureTasksLoaded).toBe(false);
		expect(dashboardTriage.failureTasks).toEqual([]);

		for (const entry of pending) {
			entry.reject(new Error(`${entry.status} query offline`));
		}
		await vi.waitFor(() => expect(dashboardTriage.failureTasksState).toBe('error'));
		expect(dashboardTriage.failureTasks).toEqual([]);
		expect(dashboardTriage.failureTasksTotal).toBe(0);
		expect(dashboardTriage.failureTasksLoaded).toBe(false);
		expect(dashboardTriage.failureTasksStale).toBe(false);
		expect(dashboardTriage.failureTasksPartial).toBe(false);
		expect(dashboardTriage.failureTasksFailedStatuses.sort()).toEqual([
			'conflict',
			'failed',
			'rejected'
		]);
		expect(dashboardTriage.attentionInput.failureTasksState).toBe('error');
		expect(dashboardTriage.attentionInput.failureTasksFailedStatuses).toHaveLength(3);
	});

	it('retains a prior empty failure acquisition as stale when a later refresh fails', async () => {
		vi.mocked(listTasks).mockResolvedValue(taskResponse([]));
		dashboardTriage.sync('1000:0', false);
		await vi.waitFor(() => expect(dashboardTriage.failureTasksState).toBe('ready'));
		expect(dashboardTriage.failureTasksLoaded).toBe(true);
		expect(dashboardTriage.failureTasksStale).toBe(false);
		expect(dashboardTriage.failureTasks).toEqual([]);

		vi.mocked(listTasks).mockRejectedValue(new Error('tasks offline'));
		dashboardTriage.sync('2000:0', false);
		await vi.waitFor(() => expect(dashboardTriage.failureTasksState).toBe('error'));
		expect(dashboardTriage.failureTasks).toEqual([]);
		expect(dashboardTriage.failureTasksLoaded).toBe(true);
		expect(dashboardTriage.failureTasksStale).toBe(true);
		expect(dashboardTriage.failureTasksPartial).toBe(false);
		expect(dashboardTriage.failureTasksFailedStatuses.sort()).toEqual([
			'conflict',
			'failed',
			'rejected'
		]);
	});

	it('preserves successful status rows and stale retained rows when one of three status queries fails', async () => {
		vi.mocked(listTasks).mockImplementation(async (req) => {
			if (req.filters.status === 'failed') {
				return taskResponse([task({ task_id: 'failed-old', finished_unix_ms: 100 })], 4);
			}
			if (req.filters.status === 'rejected') {
				return taskResponse(
					[task({ task_id: 'rejected-old', status: 'Rejected', finished_unix_ms: 200 })],
					2
				);
			}
			return taskResponse([task({ task_id: 'conflict-old', status: 'Conflict' })], 1);
		});
		dashboardTriage.sync('1000:0', false);
		await vi.waitFor(() => expect(dashboardTriage.failureTasksState).toBe('ready'));
		expect(dashboardTriage.failureTasksTotal).toBe(7);

		vi.mocked(listTasks).mockImplementation(async (req) => {
			if (req.filters.status === 'failed') {
				throw new Error('failed status offline');
			}
			if (req.filters.status === 'rejected') {
				return taskResponse(
					[task({ task_id: 'rejected-new', status: 'Rejected', finished_unix_ms: 400 })],
					3
				);
			}
			return taskResponse([task({ task_id: 'conflict-new', status: 'Conflict' })], 1);
		});
		dashboardTriage.sync('2000:0', false);
		await vi.waitFor(() => expect(dashboardTriage.failureTasksState).toBe('error'));

		expect(dashboardTriage.failureTasksPartial).toBe(true);
		expect(dashboardTriage.failureTasksStale).toBe(true);
		expect(dashboardTriage.failureTasksLoaded).toBe(true);
		expect(dashboardTriage.failureTasksFailedStatuses).toEqual(['failed']);
		expect(dashboardTriage.failureTasks.map((row) => row.task_id).sort()).toEqual([
			'conflict-new',
			'failed-old',
			'rejected-new'
		]);
		// Retained failed status total (4) + fresh rejected (3) + conflict (1).
		expect(dashboardTriage.failureTasksTotal).toBe(8);
		expect(dashboardTriage.attentionInput.failureTasksPartial).toBe(true);
		expect(dashboardTriage.attentionInput.failureTasksFailedStatuses).toEqual(['failed']);

		// A later full success clears partial/stale state and replaces retained rows.
		vi.mocked(listTasks).mockImplementation(async (req) => {
			if (req.filters.status === 'failed') {
				return taskResponse(
					[task({ task_id: 'failed-new', finished_unix_ms: 500 })],
					1
				);
			}
			return taskResponse([], 0);
		});
		dashboardTriage.sync('3000:0', false);
		await vi.waitFor(() => expect(dashboardTriage.failureTasksState).toBe('ready'));
		expect(dashboardTriage.failureTasksPartial).toBe(false);
		expect(dashboardTriage.failureTasksStale).toBe(false);
		expect(dashboardTriage.failureTasksFailedStatuses).toEqual([]);
		expect(dashboardTriage.failureTasks.map((row) => row.task_id)).toEqual(['failed-new']);
		expect(dashboardTriage.failureTasksTotal).toBe(1);
	});

	it('reports partial failure without stale retention when the failed status has never loaded', async () => {
		vi.mocked(listTasks).mockImplementation(async (req) => {
			if (req.filters.status === 'failed') {
				throw new Error('failed status offline');
			}
			if (req.filters.status === 'rejected') {
				return taskResponse(
					[task({ task_id: 'rejected-1', status: 'Rejected' })],
					1
				);
			}
			return taskResponse([], 0);
		});
		dashboardTriage.sync('1000:0', false);
		await vi.waitFor(() => expect(dashboardTriage.failureTasksState).toBe('error'));
		expect(dashboardTriage.failureTasksPartial).toBe(true);
		expect(dashboardTriage.failureTasksStale).toBe(false);
		expect(dashboardTriage.failureTasksLoaded).toBe(true);
		expect(dashboardTriage.failureTasksFailedStatuses).toEqual(['failed']);
		expect(dashboardTriage.failureTasks.map((row) => row.task_id)).toEqual(['rejected-1']);
		expect(dashboardTriage.failureTasksTotal).toBe(1);
	});

	it('discards late incident results after reset clears session state', async () => {
		let resolveIncident!: (value: { incidents: Incident[]; total: number }) => void;
		vi.mocked(listIncidents).mockReturnValueOnce(
			new Promise((resolve) => {
				resolveIncident = resolve;
			})
		);
		dashboardTriage.sync('1000:0', false);
		await vi.waitFor(() => expect(listIncidents).toHaveBeenCalledTimes(1));

		dashboardTriage.reset();
		resolveIncident({ incidents: [incident({ alert_id: 'late-1' })], total: 1 });
		await Promise.resolve();
		await Promise.resolve();

		expect(dashboardTriage.incidents).toEqual([]);
		expect(dashboardTriage.incidentsState).toBe('idle');
		expect(dashboardTriage.incidentsLoaded).toBe(false);
	});
});

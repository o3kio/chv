import { describe, expect, it } from 'vitest';
import type { TaskListItem } from '#lib/bff/types.ts';
import {
	buildTaskTrayView,
	MAX_TRAY_ACTIVE,
	MAX_TRAY_FAILURES,
	TASK_TRAY_FAILURE_STATUSES,
	type TaskTrayOutcomeLike
} from './task-tray-model';

function task(overrides: Partial<TaskListItem>): TaskListItem {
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

function outcome(overrides: Partial<TaskTrayOutcomeLike>): TaskTrayOutcomeLike {
	return {
		operationId: 'op-1',
		phase: 'accepted-running',
		action: 'CreateVm',
		targetKind: 'vm',
		targetId: 'vm-1',
		createdAt: 1000,
		updatedAt: 2000,
		...overrides
	};
}

describe('task tray view model', () => {
	it('shows active operations and recent failures, redacting diagnostics', () => {
		const view = buildTaskTrayView(
			[
				task({ task_id: 'active-1' }),
				task({
					task_id: 'failed-1',
					status: 'Failed',
					finished_unix_ms: 2000,
					error_code: 'AGENT_REJECTED',
					error_message: 'failed\npassword=hidden\nPATH=/usr/bin'
				})
			],
			[]
		);
		expect(view.active.map((t) => t.task_id)).toEqual(['active-1']);
		expect(view.recentFailures).toHaveLength(1);
		expect(view.recentFailures[0].error_code).toBe('AGENT_REJECTED');
		expect(view.recentFailures[0].error_message).not.toContain('hidden');
		expect(view.recentFailures[0].error_message).not.toContain('/usr/bin');
	});

	it('surfaces accepted in-session operations and deduplicates fetched rows', () => {
		const view = buildTaskTrayView(
			[task({ task_id: 'op-1', operation: 'CreateVm' })],
			[outcome({ operationId: 'op-1' }), outcome({ operationId: 'op-2', action: 'StartVm' })]
		);
		expect(view.active.map((t) => t.task_id)).toEqual(['op-1', 'op-2']);
		expect(view.activeCount).toBe(2);
	});

	it('suppresses a stale active row once a terminal outcome arrives and records a failure', () => {
		const view = buildTaskTrayView(
			[task({ task_id: 'op-1', status: 'Running' })],
			[
				outcome({
					operationId: 'op-1',
					phase: 'terminal-failure',
					recordedStatus: 'Failed',
					errorCode: 'AGENT_REJECTED',
					errorMessage: 'refused'
				})
			]
		);
		expect(view.active).toEqual([]);
		expect(view.recentFailures).toHaveLength(1);
		expect(view.recentFailures[0]).toMatchObject({
			task_id: 'op-1',
			status: 'Failed',
			error_code: 'AGENT_REJECTED',
			error_message: 'refused'
		});
	});

	it('keeps older active tasks visible and uses server totals when a query is capped', () => {
		const view = buildTaskTrayView(
			[
				task({ task_id: 'older-active', started_unix_ms: 50 }),
				task({ task_id: 'newer-active', started_unix_ms: 1000 }),
				task({
					task_id: 'failed-1',
					status: 'Failed',
					started_unix_ms: 1000,
					finished_unix_ms: 2000
				})
			],
			[],
			{ activeCount: 150, failureCount: 137 }
		);
		expect(view.active.map((t) => t.task_id)).toContain('older-active');
		expect(view.activeCount).toBe(150);
		expect(view.failureCount).toBe(137);
	});

	it('bounds the visible active and failure lists while preserving truthful totals', () => {
		const activeRows = Array.from({ length: MAX_TRAY_ACTIVE + 4 }, (_, index) =>
			task({ task_id: `active-${index}`, started_unix_ms: 1000 + index })
		);
		const failedRows = Array.from({ length: MAX_TRAY_FAILURES + 3 }, (_, index) =>
			task({
				task_id: `failed-${index}`,
				status: 'Failed',
				started_unix_ms: 1000 + index,
				finished_unix_ms: 2000 + index
			})
		);
		const view = buildTaskTrayView([...activeRows, ...failedRows], []);
		expect(view.active).toHaveLength(MAX_TRAY_ACTIVE);
		expect(view.recentFailures).toHaveLength(MAX_TRAY_FAILURES);
		expect(view.activeCount).toBe(MAX_TRAY_ACTIVE + 4);
		expect(view.failureCount).toBe(MAX_TRAY_FAILURES + 3);
	});
	it('treats RetryPending and AwaitingOperatorInput as active tasks', () => {
		const view = buildTaskTrayView(
			[
				task({ task_id: 'retry', status: 'RetryPending', started_unix_ms: 2000 }),
				task({ task_id: 'await', status: 'AwaitingOperatorInput', started_unix_ms: 1000 }),
				task({ task_id: 'done', status: 'Succeeded', started_unix_ms: 3000 })
			],
			[]
		);
		expect(view.active.map((item) => item.task_id)).toEqual(['retry', 'await']);
		expect(view.activeCount).toBe(2);
		expect(view.recentFailures).toEqual([]);
	});

	it('shows every terminal failure status in recent failures and preserves aggregate totals', () => {
		const rows = TASK_TRAY_FAILURE_STATUSES.map((status, index) =>
			task({
				task_id: `failure-${status}`,
				status,
				started_unix_ms: 1000 + index,
				finished_unix_ms: 2000 + index
			})
		);
		const view = buildTaskTrayView(rows, []);
		expect(view.active).toEqual([]);
		expect(view.recentFailures.map((item) => item.task_id)).toEqual(
			TASK_TRAY_FAILURE_STATUSES.map((status) => `failure-${status}`).reverse()
		);
		expect(view.failureCount).toBe(TASK_TRAY_FAILURE_STATUSES.length);

		const capped = buildTaskTrayView(rows.slice(0, 1), [], { failureCount: 149 });
		expect(capped.failureCount).toBe(149);
	});

});

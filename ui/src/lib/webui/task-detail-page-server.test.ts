import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/bff/tasks.ts', () => ({
	getTask: vi.fn(),
	listTasks: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('token-123')
}));

import { getTask } from '#lib/bff/tasks.ts';
import { load } from '../../routes/tasks/[task_id]/+page';

const mockedGetTask = vi.mocked(getTask);

function params(taskId: string) {
	return { task_id: taskId };
}

describe('task detail page load', () => {
	beforeEach(() => {
		mockedGetTask.mockReset();
	});

	it('loads the same task from /v1/tasks/get with the auth token and redacts diagnostics', async () => {
		mockedGetTask.mockResolvedValue({
			detail: {
				task_id: 'task-1',
				status: 'Failed',
				operation: 'StartVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				actor: 'admin',
				started_unix_ms: 1_700_000_000_000,
				finished_unix_ms: 1_700_000_004_000,
				error_code: 'AGENT_REJECTED',
				error_message: 'boot failed\npassword=not-for-display\nPATH=/usr/bin\nCHV_TOKEN=also-secret'
			}
		});

		const result = (await load({
			params: params('task-1')
		} as Parameters<typeof load>[0])) as any;

		expect(mockedGetTask).toHaveBeenCalledWith({ task_id: 'task-1' }, 'token-123');
		expect(result.state).toBe('ready');
		expect(result.task).toMatchObject({
			task_id: 'task-1',
			operation: 'StartVm',
			error_code: 'AGENT_REJECTED'
		});
		expect(result.task.error_message).toContain('boot failed');
		expect(result.task.error_message).not.toContain('not-for-display');
		expect(result.task.error_message).not.toContain('/usr/bin');
		expect(result.task.error_message).not.toContain('also-secret');
	});

	it('returns explicit forbidden, not-found and unavailable states', async () => {
		mockedGetTask.mockRejectedValueOnce({ status: 403, message: 'forbidden: secret policy' });
		const forbidden = (await load({ params: params('task-1') } as Parameters<typeof load>[0])) as any;
		expect(forbidden).toMatchObject({ state: 'forbidden', task: null });
		expect(JSON.stringify(forbidden)).not.toContain('secret policy');

		mockedGetTask.mockRejectedValueOnce({ status: 404, message: 'task task-x not found' });
		const missing = (await load({ params: params('task-x') } as Parameters<typeof load>[0])) as any;
		expect(missing).toMatchObject({ state: 'not_found', task: null });

		mockedGetTask.mockRejectedValueOnce({ status: 503, message: 'database unavailable' });
		const unavailable = (await load({ params: params('task-y') } as Parameters<typeof load>[0])) as any;
		expect(unavailable).toMatchObject({ state: 'unavailable', task: null });
	});

	it('treats malformed or mismatched task-get responses as unavailable, never as another task', async () => {
		mockedGetTask.mockResolvedValueOnce({ detail: undefined } as any);
		const malformed = (await load({ params: params('task-1') } as Parameters<typeof load>[0])) as any;
		expect(malformed).toMatchObject({ state: 'unavailable', task: null });

		mockedGetTask.mockResolvedValueOnce({
			detail: {
				task_id: 'task-other',
				status: 'Succeeded',
				operation: 'CreateVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				actor: 'admin',
				started_unix_ms: 1
			}
		});
		const mismatched = (await load({ params: params('task-1') } as Parameters<typeof load>[0])) as any;
		expect(mismatched).toMatchObject({ state: 'unavailable', task: null });
	});
});

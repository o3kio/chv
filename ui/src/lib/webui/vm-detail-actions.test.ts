import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
	executeVmLifecycleActionDetailed,
	migrateVmFromDetail
} from './vm-detail-actions.ts';
import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
import { mutateVm } from '#lib/bff/vms.ts';

vi.mock('#lib/stores/mutation.svelte.ts', () => ({
	mutateWithRefresh: vi.fn(),
	isMutationOutcomeError: vi.fn(() => false)
}));
vi.mock('#lib/bff/vms.ts', () => ({
	deleteVm: vi.fn(),
	mutateVm: vi.fn()
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredRole: vi.fn(() => 'admin'),
	getStoredToken: vi.fn(() => 'token')
}));

describe('vm detail operations', () => {
	beforeEach(() => {
		vi.mocked(isMutationOutcomeError).mockReturnValue(false);
	});

	afterEach(() => {
		vi.resetAllMocks();
	});

	it('retains the instance name as the migration outcome target label', async () => {
		vi.mocked(mutateVm).mockResolvedValue({ accepted: true, task_id: 'task-migrate-1' } as never);
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => {
			await fn();
			return { accepted: true } as never;
		});

		await expect(migrateVmFromDetail('vm-1', 'web-server', 'node-2')).resolves.toBe(true);
		expect(mutateVm).toHaveBeenCalledWith(
			{
				vm_id: 'vm-1',
				action: 'migrate',
				force: false,
				target_node_id: 'node-2',
				pause_first: true
			},
			'token'
		);
		expect(mutateWithRefresh).toHaveBeenCalledWith(
			expect.any(Function),
			expect.objectContaining({
				patterns: ['vms:'],
				detailId: 'vm-1',
				successMessage: 'Migration of instance vm-1 accepted',
				errorMessage: 'Migration failed',
				operation: expect.objectContaining({
					action: 'MigrateVm',
					actionLabel: 'Migrate instance',
					targetKind: 'vm',
					targetId: 'vm-1',
					targetLabel: 'web-server',
					expectOperationReference: true
				})
			})
		);
	});

	it('maps an accepted lifecycle task_id into the detailed result', async () => {
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => {
			await fn();
			return { accepted: true, task_id: ' task-start-1 ' } as never;
		});

		await expect(executeVmLifecycleActionDetailed('vm-1', 'web-server', 'start')).resolves.toEqual(
			{ ok: true, taskId: 'task-start-1', outcomePhase: null }
		);
		expect(mutateVm).toHaveBeenCalledWith(
			{ vm_id: 'vm-1', action: 'start', force: false },
			'token'
		);
	});

	it('maps the legacy operation_id alias from accepted lifecycle results', async () => {
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => {
			await fn();
			return { accepted: true, operation_id: ' op-shutdown-1 ' } as never;
		});

		await expect(
			executeVmLifecycleActionDetailed('vm-1', 'web-server', 'shutdown')
		).resolves.toEqual({ ok: true, taskId: 'op-shutdown-1', outcomePhase: null });
		expect(mutateVm).toHaveBeenCalledWith(
			{ vm_id: 'vm-1', action: 'stop', force: false },
			'token'
		);
	});

	it('forwards pause and resume as their own mutate actions', async () => {
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => {
			await fn();
			return { accepted: true, task_id: ' task-pause-1 ' } as never;
		});

		await expect(
			executeVmLifecycleActionDetailed('vm-1', 'web-server', 'pause')
		).resolves.toEqual({ ok: true, taskId: 'task-pause-1', outcomePhase: null });
		expect(mutateVm).toHaveBeenCalledWith(
			{ vm_id: 'vm-1', action: 'pause', force: false },
			'token'
		);
		expect(mutateWithRefresh).toHaveBeenLastCalledWith(
			expect.any(Function),
			expect.objectContaining({
				operation: expect.objectContaining({
					action: 'PauseVm',
					actionLabel: 'Pause instance'
				})
			})
		);

		await executeVmLifecycleActionDetailed('vm-1', 'web-server', 'resume');
		expect(mutateVm).toHaveBeenLastCalledWith(
			{ vm_id: 'vm-1', action: 'resume', force: false },
			'token'
		);
		expect(mutateWithRefresh).toHaveBeenLastCalledWith(
			expect.any(Function),
			expect.objectContaining({
				operation: expect.objectContaining({
					action: 'ResumeVm',
					actionLabel: 'Resume instance'
				})
			})
		);
	});

	it('maps a mutation outcome failure with an operation id', async () => {
		vi.mocked(isMutationOutcomeError).mockReturnValue(true);
		vi.mocked(mutateWithRefresh).mockRejectedValue({
			operationId: 'op-restart-1',
			outcomePhase: 'ambiguous',
			message: 'accepted but unknown'
		});

		await expect(
			executeVmLifecycleActionDetailed('vm-1', 'web-server', 'restart')
		).resolves.toEqual({ ok: false, taskId: 'op-restart-1', outcomePhase: 'ambiguous' });
	});

	it('maps a mutation outcome failure without an operation id', async () => {
		vi.mocked(isMutationOutcomeError).mockReturnValue(true);
		vi.mocked(mutateWithRefresh).mockRejectedValue({
			operationId: null,
			outcomePhase: 'refresh-unknown',
			message: 'refresh failed'
		});

		await expect(
			executeVmLifecycleActionDetailed('vm-1', 'web-server', 'start')
		).resolves.toEqual({ ok: false, taskId: null, outcomePhase: 'refresh-unknown' });

		vi.mocked(isMutationOutcomeError).mockReturnValue(false);
		vi.mocked(mutateWithRefresh).mockRejectedValue(new Error('plain failure'));
		await expect(
			executeVmLifecycleActionDetailed('vm-1', 'web-server', 'start')
		).resolves.toEqual({ ok: false, taskId: null, outcomePhase: null });
	});
});

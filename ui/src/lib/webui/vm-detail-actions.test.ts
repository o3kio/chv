import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
	executeConsoleRestart,
	executeVmLifecycleActionDetailed,
	generateNmiOperationId,
	injectNmiFromDetail,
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

	it('sends NMI through mutateWithRefresh with a fresh operation id and truthful copy', async () => {
		vi.mocked(mutateVm).mockResolvedValue({ accepted: true, task_id: 'nmi-op-1' } as never);
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => {
			await fn();
			return { accepted: true } as never;
		});

		await expect(injectNmiFromDetail('vm-1', 'web-server')).resolves.toBe(true);
		const first = vi.mocked(mutateVm).mock.calls[0][0];
		expect(first).toMatchObject({ vm_id: 'vm-1', action: 'nmi', force: false });
		expect(first.operation_id).toMatch(/^nmi-/);
		expect(vi.mocked(mutateVm).mock.calls[0][1]).toBe('token');
		expect(mutateWithRefresh).toHaveBeenCalledWith(
			expect.any(Function),
			expect.objectContaining({
				patterns: ['vms:'],
				detailId: 'vm-1',
				successMessage: 'NMI injection into instance vm-1 accepted',
				errorMessage: 'NMI injection failed',
				operation: expect.objectContaining({
					action: 'InjectNmiVm',
					actionLabel: 'Inject NMI',
					targetKind: 'vm',
					targetId: 'vm-1',
					targetLabel: 'web-server',
					expectOperationReference: true
				})
			})
		);

		await expect(injectNmiFromDetail('vm-1', 'web-server')).resolves.toBe(true);
		const second = vi.mocked(mutateVm).mock.calls[1][0];
		expect(second.operation_id).toMatch(/^nmi-/);
		expect(second.operation_id).not.toBe(first.operation_id);
	});

	it('generates distinct safe NMI operation ids', () => {
		const ids = new Set(Array.from({ length: 8 }, () => generateNmiOperationId()));
		expect(ids.size).toBe(8);
		for (const id of ids) {
			expect(id).toMatch(/^nmi-[A-Za-z0-9._-]+$/);
			expect(id.length).toBeLessThanOrEqual(128);
		}
	});

	it('returns false when the NMI mutation fails', async () => {
		vi.mocked(mutateWithRefresh).mockRejectedValue(new Error('refused'));
		await expect(injectNmiFromDetail('vm-1', 'web-server')).resolves.toBe(false);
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
			message: 'accepted but unknown',
			outcomeKey: 'request:restart-1'
		});

		await expect(
			executeVmLifecycleActionDetailed('vm-1', 'web-server', 'restart')
		).resolves.toEqual({
			ok: false,
			taskId: 'op-restart-1',
			outcomePhase: 'ambiguous',
			outcomeKey: 'request:restart-1'
		});
	});

	it('maps a mutation outcome failure without an operation id', async () => {
		vi.mocked(isMutationOutcomeError).mockReturnValue(true);
		vi.mocked(mutateWithRefresh).mockRejectedValue({
			operationId: null,
			outcomePhase: 'refresh-unknown',
			message: 'refresh failed',
			outcomeKey: 'request:restart-2'
		});

		await expect(
			executeVmLifecycleActionDetailed('vm-1', 'web-server', 'start')
		).resolves.toEqual({
			ok: false,
			taskId: null,
			outcomePhase: 'refresh-unknown',
			outcomeKey: 'request:restart-2'
		});

		vi.mocked(isMutationOutcomeError).mockReturnValue(false);
		vi.mocked(mutateWithRefresh).mockRejectedValue(new Error('plain failure'));
		await expect(
			executeVmLifecycleActionDetailed('vm-1', 'web-server', 'start')
		).resolves.toEqual({ ok: false, taskId: null, outcomePhase: null, outcomeKey: null });
	});

	it('routes the console restart through pending restart tracking and preserves the task result', async () => {
		vi.mocked(mutateWithRefresh).mockImplementation(async (fn) => {
			await fn();
			return { accepted: true, task_id: 'task-restart-1' } as never;
		});
		const runner = {
			runPendingAction: vi.fn(async (_action: string, execute: () => Promise<unknown>) => {
				const result = (await execute()) as { ok?: boolean };
				return result.ok ?? false;
			})
		};

		await expect(executeConsoleRestart(runner, 'vm-1', 'web-server')).resolves.toEqual({
			ok: true,
			taskId: 'task-restart-1',
			outcomePhase: null
		});
		expect(runner.runPendingAction).toHaveBeenCalledWith('restart', expect.any(Function));
		expect(mutateVm).toHaveBeenCalledWith(
			{ vm_id: 'vm-1', action: 'restart', force: false },
			'token'
		);
	});
});

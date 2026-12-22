import { beforeEach, describe, expect, it, vi } from 'vitest';

// mutation.svelte.ts pulls in live-state.svelte.ts which transitively imports
// SvelteKit modules. Mock both so this suite runs under jsdom without a
// SvelteKit runtime, mirroring live-state.test.ts.
vi.mock('$app/env/public', () => ({
	PUBLIC_CHV_API_BASE_URL: ''
}));

vi.mock('$app/navigation', () => ({
	goto: vi.fn(),
	refreshAll: vi.fn()
}));

import { liveState } from './live-state.svelte';
import { mutateWithRefresh, isMutationOutcomeError } from './mutation.svelte';
import { operationOutcomes } from './operation-outcome.svelte';
import { toast } from './toast.svelte';

class FakeBffError extends Error {
	status: number;
	code: string;
	constructor(message: string, status: number, code: string) {
		super(message);
		this.name = 'BFFError';
		this.status = status;
		this.code = code;
	}
}

const createContext = {
	action: 'CreateVm',
	actionLabel: 'Create VM',
	targetKind: 'vm',
	targetLabel: 'web-1',
	pendingNote: 'The guest is not running until the operation completes.',
	expectOperationReference: true
};

const deleteContext = {
	action: 'DeleteVm',
	actionLabel: 'Delete VM',
	targetKind: 'vm',
	targetId: 'vm-1',
	targetLabel: 'web-1',
	pendingNote: 'The instance remains until the deletion operation completes.',
	expectOperationReference: true
};

describe('mutateWithRefresh', () => {
	let refreshSpy: ReturnType<typeof vi.spyOn>;

	beforeEach(() => {
		vi.restoreAllMocks();
		operationOutcomes.clear();
		toast.clear();
		refreshSpy = vi.spyOn(liveState, 'invalidateAndRefresh').mockResolvedValue(undefined);
	});

	it('forwards patterns, sidebar, detailId, delayMs to liveState.invalidateAndRefresh on success', async () => {
		const mutator = vi.fn().mockResolvedValue({ id: 'vm-1' });

		const result = await mutateWithRefresh(mutator, {
			patterns: ['vms:', 'nodes:'],
			sidebar: false,
			detailId: 'abc-123',
			delayMs: 750
		});

		expect(result).toEqual({ id: 'vm-1' });
		expect(mutator).toHaveBeenCalledTimes(1);
		expect(refreshSpy).toHaveBeenCalledTimes(1);
		expect(refreshSpy).toHaveBeenCalledWith({
			patterns: ['vms:', 'nodes:'],
			sidebar: false,
			detailId: 'abc-123',
			delayMs: 750
		});
	});

	it('defaults sidebar to true when not provided', async () => {
		const mutator = vi.fn().mockResolvedValue('ok');
		await mutateWithRefresh(mutator, { patterns: ['vms:'] });
		expect(refreshSpy).toHaveBeenCalledWith(expect.objectContaining({ sidebar: true }));
	});

	it('shows success toast for a synchronous response after refresh succeeds', async () => {
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({ id: 'vm-1' });

		await mutateWithRefresh(mutator, { successMessage: 'VM created' });

		expect(successSpy).toHaveBeenCalledTimes(1);
		expect(successSpy).toHaveBeenCalledWith('VM created');
	});

	it('invokes successMessage callback with the synchronous result', async () => {
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({ id: 'vm-42', name: 'web-1' });
		const successMessage = vi.fn(
			(r: { id: string; name: string }) => `Created ${r.name} (${r.id})`
		);

		await mutateWithRefresh(mutator, { successMessage });

		expect(successMessage).toHaveBeenCalledWith({ id: 'vm-42', name: 'web-1' });
		expect(successSpy).toHaveBeenCalledWith('Created web-1 (vm-42)');
	});

	it('calls onSuccess only after the mutation refresh succeeds', async () => {
		const order: string[] = [];
		refreshSpy.mockImplementation(async () => {
			order.push('refresh');
		});
		const onSuccess = vi.fn(async () => {
			order.push('onSuccess');
		});

		const result = await mutateWithRefresh(
			async () => {
				order.push('mutate');
				return { id: 'vm-1' };
			},
			{ patterns: ['vms:'], onSuccess }
		);

		expect(result).toEqual({ id: 'vm-1' });
		expect(order).toEqual(['mutate', 'refresh', 'onSuccess']);
		expect(onSuccess).toHaveBeenCalledWith({ id: 'vm-1' });
	});

	it('calls onSuccess after an accepted operation refresh succeeds', async () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const onSuccess = vi.fn();
		const response = {
			accepted: true,
			task_id: 'op-create-1',
			vm_id: 'vm-1',
			summary: "Creating VM 'web-1'",
			next_refresh_path: '/api/v1/tasks/op-create-1'
		};

		const result = await mutateWithRefresh(
			async () => response,
			{ patterns: ['vms:'], operation: createContext, onSuccess }
		);

		expect(onSuccess).toHaveBeenCalledWith(result);
		expect(onSuccess).toHaveBeenCalledTimes(1);
		expect(refreshSpy).toHaveBeenCalledTimes(1);
	});

	it('does not call onSuccess when the mutation rejects or its refresh fails', async () => {
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const rejectedOnSuccess = vi.fn();

		await expect(
			mutateWithRefresh(async () => Promise.reject(new Error('nope')), {
				onSuccess: rejectedOnSuccess
			})
		).rejects.toThrow('nope');
		expect(rejectedOnSuccess).not.toHaveBeenCalled();

		refreshSpy.mockRejectedValueOnce(new Error('inventory unavailable'));
		const refreshFailedOnSuccess = vi.fn();
		await mutateWithRefresh(async () => ({ id: 'vm-1' }), {
			patterns: ['vms:'],
			onSuccess: refreshFailedOnSuccess
		});
		expect(refreshFailedOnSuccess).not.toHaveBeenCalled();
	});

	it('calls onSuccess directly after success when skipRefresh is true', async () => {
		const onSuccess = vi.fn();
		const result = await mutateWithRefresh(async () => ({ id: 'vm-1' }), {
			skipRefresh: true,
			onSuccess
		});

		expect(result).toEqual({ id: 'vm-1' });
		expect(refreshSpy).not.toHaveBeenCalled();
		expect(onSuccess).toHaveBeenCalledWith({ id: 'vm-1' });
	});

	it('never calls onSuccess for rejected, terminal-failure, terminal-cancelled, or ambiguous outcomes', async () => {
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const onSuccess = vi.fn();

		await expect(
			mutateWithRefresh(
				async () => ({
					accepted: false,
					error_code: 'VM_BUSY',
					error_message: 'VM is busy',
					vm_id: 'vm-1'
				}),
				{ patterns: ['vms:'], operation: createContext, onSuccess }
			)
		).rejects.toMatchObject({ outcomePhase: 'rejected' });

		await expect(
			mutateWithRefresh(
				async () => ({
					accepted: true,
					task_id: 'op-terminal-failed',
					vm_id: 'vm-1',
					recorded_status: 'Failed',
					error_code: 'DELETE_FAILED',
					error_message: 'disk busy'
				}),
				{ patterns: ['vms:'], operation: deleteContext, onSuccess }
			)
		).rejects.toMatchObject({ outcomePhase: 'terminal-failure' });

		await expect(
			mutateWithRefresh(
				async () => ({
					accepted: true,
					task_id: 'op-terminal-cancelled',
					vm_id: 'vm-1',
					recorded_status: 'Cancelled'
				}),
				{ patterns: ['vms:'], operation: deleteContext, onSuccess }
			)
		).rejects.toMatchObject({ outcomePhase: 'terminal-cancelled' });

		await expect(
			mutateWithRefresh(
				async () => ({
					accepted: true,
					vm_id: 'vm-1',
					summary: "Creating VM 'web-1'"
				}),
				{ patterns: ['vms:'], operation: createContext, onSuccess }
			)
		).rejects.toMatchObject({ outcomePhase: 'ambiguous' });

		expect(onSuccess).not.toHaveBeenCalled();
	});

	it('never calls onSuccess when post-mutation refresh fails', async () => {
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const onSuccess = vi.fn();

		refreshSpy.mockRejectedValueOnce(new Error('inventory unavailable'));
		await expect(
			mutateWithRefresh(
				async () => ({
					accepted: true,
					task_id: 'op-refresh-failed',
					vm_id: 'vm-1',
					summary: "Starting VM 'web-1'"
				}),
				{
					patterns: ['vms:'],
					operation: createContext,
					throwOnRefreshFailure: true,
					onSuccess
				}
			)
		).rejects.toMatchObject({ outcomePhase: 'refresh-unknown' });

		refreshSpy.mockRejectedValueOnce(new Error('inventory unavailable'));
		const operationResult = await mutateWithRefresh(
			async () => ({
				accepted: true,
				task_id: 'op-refresh-unknown-returned',
				vm_id: 'vm-1',
				summary: "Starting VM 'web-1'"
			}),
			{ patterns: ['vms:'], operation: createContext, onSuccess }
		);
		expect(operationResult).toMatchObject({ task_id: 'op-refresh-unknown-returned' });

		refreshSpy.mockRejectedValueOnce(new Error('inventory unavailable'));
		await expect(
			mutateWithRefresh(async () => ({ id: 'vm-1' }), {
				patterns: ['vms:'],
				throwOnRefreshFailure: true,
				onSuccess
			})
		).rejects.toMatchObject({ outcomePhase: 'refresh-unknown' });

		expect(onSuccess).not.toHaveBeenCalled();
	});

	it('propagates an onSuccess callback throw after a synchronous mutation and refresh succeeded', async () => {
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const hookError = new Error('post-success hook failed');
		const onSuccess = vi.fn().mockRejectedValue(hookError);

		await expect(
			mutateWithRefresh(async () => ({ id: 'vm-1' }), {
				patterns: ['vms:'],
				successMessage: 'VM saved',
				onSuccess
			})
		).rejects.toBe(hookError);

		expect(refreshSpy).toHaveBeenCalledTimes(1);
		expect(successSpy).toHaveBeenCalledWith('VM saved');
		expect(errorSpy).not.toHaveBeenCalled();
		expect(onSuccess).toHaveBeenCalledWith({ id: 'vm-1' });
	});

	it('propagates an onSuccess callback throw after an accepted operation refresh succeeded', async () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const hookError = new Error('accepted hook failed');
		const onSuccess = vi.fn().mockRejectedValue(hookError);

		await expect(
			mutateWithRefresh(
				async () => ({
					accepted: true,
					task_id: 'op-hook-throw',
					vm_id: 'vm-1',
					summary: "Starting VM 'web-1'"
				}),
				{ patterns: ['vms:'], operation: createContext, onSuccess }
			)
		).rejects.toBe(hookError);

		expect(refreshSpy).toHaveBeenCalledTimes(1);
		expect(errorSpy).not.toHaveBeenCalled();
		expect(onSuccess).toHaveBeenCalledTimes(1);
	});

	it('does not call invalidateAndRefresh when skipRefresh is true', async () => {
		const mutator = vi.fn().mockResolvedValue('ok');
		const result = await mutateWithRefresh(mutator, { skipRefresh: true });
		expect(result).toBe('ok');
		expect(refreshSpy).not.toHaveBeenCalled();
	});

	it('returns run-based results with nullable task_id after refresh without operation toasts', async () => {
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const infoSpy = vi.spyOn(toast, 'info').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const operation = {
			action: 'ApplyArchitecture',
			actionLabel: 'Apply architecture',
			targetKind: 'architecture',
			targetId: 'arch-1',
			targetLabel: 'arch-1'
		};

		for (const task_id of [null, 'op-run-1']) {
			const response = {
				run_id: 'run-1',
				task_id,
				status: 'running',
				started_at: null,
				architecture_id: 'arch-1',
				architecture_version_id: 'ver-1',
				plan_id: 'plan-1'
			};
			const mutator = vi.fn().mockResolvedValue(response);
			const result = await mutateWithRefresh(mutator, {
				patterns: ['architectures:'],
				detailId: 'arch-1',
				skipOperationNormalization: true,
				operation
			});
			expect(result).toEqual(response);
		}

		expect(refreshSpy).toHaveBeenCalledTimes(2);
		expect(successSpy).not.toHaveBeenCalled();
		expect(infoSpy).not.toHaveBeenCalled();
		expect(errorSpy).not.toHaveBeenCalled();
		expect(operationOutcomes.entries).toHaveLength(0);
	});

	it('reports an accepted create with operation reference and never emits completed success', async () => {
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const infoSpy = vi.spyOn(toast, 'info').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: true,
			task_id: 'op-create-1',
			vm_id: 'vm-1',
			summary: "Creating VM 'web-1'",
			next_refresh_path: '/api/v1/tasks/op-create-1'
		});

		const result = await mutateWithRefresh(mutator, {
			patterns: ['vms:'],
			successMessage: 'VM created successfully',
			operation: createContext
		});

		expect(result).toMatchObject({ task_id: 'op-create-1' });
		expect(successSpy).not.toHaveBeenCalled();
		expect(infoSpy).toHaveBeenCalledTimes(1);
		const [message, options] = infoSpy.mock.calls[0] as any[];
		expect(message).toContain('Create VM accepted');
		expect(message).toContain('web-1');
		expect(message).toContain('op-create-1');
		expect(message).toContain('not running');
		expect(options.key).toBe('op:op-create-1');
		expect(options.action.href).toBe('/tasks/op-create-1');
		expect(operationOutcomes.byOperationId('op-create-1')?.phase).toBe('accepted-running');
		expect(refreshSpy).toHaveBeenCalledTimes(1);
	});

	it('normalizes legacy create operation_id responses into the same operation reference', async () => {
		const mutator = vi.fn().mockResolvedValue({
			vm_id: 'vm-1',
			operation_id: 'op-legacy-1',
			status: 'Accepted'
		});
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});

		await mutateWithRefresh(mutator, {
			patterns: ['vms:'],
			successMessage: 'VM created successfully',
			operation: createContext
		});

		expect(operationOutcomes.byOperationId('op-legacy-1')?.phase).toBe('accepted-running');
		expect(successSpy).not.toHaveBeenCalled();
	});

	it('never says deleted for an accepted delete and retains target/task context', async () => {
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const infoSpy = vi.spyOn(toast, 'info').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: true,
			task_id: 'op-del-1',
			vm_id: 'vm-1',
			summary: "Deleting VM 'web-1'",
			next_refresh_path: '/api/v1/tasks/op-del-1'
		});

		await mutateWithRefresh(mutator, {
			patterns: ['vms:'],
			successMessage: 'Instance web-1 deleted',
			operation: deleteContext
		});

		expect(successSpy).not.toHaveBeenCalled();
		const [message] = infoSpy.mock.calls[0] as any[];
		expect(message).toContain('Delete VM accepted');
		expect(message).toContain('web-1');
		expect(message).toContain('op-del-1');
		expect(message.toLowerCase()).not.toContain('deleted');
		const entry = operationOutcomes.byOperationId('op-del-1');
		expect(entry).toMatchObject({
			phase: 'accepted-running',
			targetId: 'vm-1',
			targetLabel: 'web-1',
			operationId: 'op-del-1'
		});
	});

	it('rejects an accepted:false response without success or refresh', async () => {
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: false,
			error_code: 'VM_BUSY',
			error_message: 'VM is busy',
			vm_id: 'vm-1'
		});

		await expect(
			mutateWithRefresh(mutator, {
				patterns: ['vms:'],
				successMessage: 'VM started successfully',
				operation: createContext
			})
		).rejects.toMatchObject({ outcomePhase: 'rejected' });

		expect(successSpy).not.toHaveBeenCalled();
		expect(errorSpy).toHaveBeenCalledWith('VM is busy');
		expect(refreshSpy).not.toHaveBeenCalled();
		const entry = operationOutcomes.entries[0];
		expect(entry).toMatchObject({
			phase: 'rejected',
			errorCode: 'VM_BUSY',
			errorMessage: 'VM is busy',
			targetLabel: 'web-1'
		});
	});

	it('reports HTTP rejection truthfully and preserves recorded context', async () => {
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const rejection = new FakeBffError('quota exceeded', 409, 'QUOTA_EXCEEDED');
		const mutator = vi.fn().mockRejectedValue(rejection);

		await expect(
			mutateWithRefresh(mutator, {
				patterns: ['vms:'],
				successMessage: 'VM created successfully',
				errorMessage: 'Failed to create VM',
				operation: createContext
			})
		).rejects.toBe(rejection);

		expect(successSpy).not.toHaveBeenCalled();
		expect(errorSpy).toHaveBeenCalledWith('Failed to create VM');
		expect(refreshSpy).not.toHaveBeenCalled();
		const entry = operationOutcomes.entries[0];
		expect(entry).toMatchObject({
			phase: 'rejected',
			errorCode: 'QUOTA_EXCEEDED',
			errorMessage: 'quota exceeded',
			targetLabel: 'web-1'
		});
	});

	it('treats timeout/network ambiguity as unknown, retains request context and never offers success', async () => {
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const timeout = new FakeBffError('Request timed out', 0, 'TIMEOUT');
		const mutator = vi.fn().mockRejectedValue(timeout);

		let caught: unknown;
		try {
			await mutateWithRefresh(mutator, {
				patterns: ['vms:'],
				successMessage: 'VM created successfully',
				operation: createContext
			});
		} catch (err) {
			caught = err;
		}

		expect(isMutationOutcomeError(caught)).toBe(true);
		expect((caught as any).outcomePhase).toBe('ambiguous');
		expect(successSpy).not.toHaveBeenCalled();
		const [message, options] = errorSpy.mock.calls[0] as any[];
		expect(message).toContain('Request outcome unknown');
		expect(message).toContain('web-1');
		expect(message).toContain('reconcile before retrying');
		expect(options.action.href).toContain('/tasks?query=');
		const entry = operationOutcomes.entries[0];
		expect(entry).toMatchObject({
			phase: 'ambiguous',
			operationId: null,
			targetLabel: 'web-1',
			action: 'CreateVm'
		});
		expect(refreshSpy).not.toHaveBeenCalled();
	});

	it('treats a missing task reference as ambiguous without inventing an operation id', async () => {
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: true,
			vm_id: 'vm-1',
			summary: "Creating VM 'web-1'"
		});

		await expect(
			mutateWithRefresh(mutator, {
				patterns: ['vms:'],
				successMessage: 'VM created successfully',
				operation: createContext
			})
		).rejects.toMatchObject({ outcomePhase: 'ambiguous' });

		expect(successSpy).not.toHaveBeenCalled();
		expect(errorSpy).toHaveBeenCalledTimes(1);
		const entry = operationOutcomes.byOperationId(null as any) ?? operationOutcomes.entries[0];
		expect(entry.phase).toBe('ambiguous');
		expect(entry.operationId).toBeNull();
		expect(entry.targetId).toBe('vm-1');
		expect(entry.targetLabel).toBe('web-1');
	});

	it('preserves normalized error and idempotency metadata when the task reference is missing', async () => {
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: true,
			vm_id: 'vm-1',
			recorded_status: 'Accepted',
			error_code: 'TASK_REF_MISSING',
			error_message: 'missing task reference',
			next_refresh_path: '/api/v1/tasks/unknown',
			retried_after: 'op-previous'
		});

		let caught: unknown;
		try {
			await mutateWithRefresh(mutator, {
				patterns: ['vms:'],
				operation: createContext
			});
		} catch (err) {
			caught = err;
		}

		expect(isMutationOutcomeError(caught)).toBe(true);
		expect((caught as any).outcomePhase).toBe('ambiguous');
		expect((caught as any).code).toBe('TASK_REF_MISSING');
		const entry = operationOutcomes.entries[0];
		expect(entry).toMatchObject({
			phase: 'ambiguous',
			errorCode: 'TASK_REF_MISSING',
			errorMessage: 'missing task reference',
			recordedStatus: 'Accepted',
			nextRefreshPath: '/api/v1/tasks/unknown',
			retriedAfter: 'op-previous',
			targetId: 'vm-1',
			targetLabel: 'web-1'
		});
		expect(entry.message).toContain('[TASK_REF_MISSING]');
		expect(entry.message).toContain('missing task reference');
		expect(errorSpy).toHaveBeenCalledWith(
			expect.stringContaining('[TASK_REF_MISSING]'),
			expect.anything()
		);
	});

	it('retains an operation reference included with an explicit accepted:false rejection', async () => {
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: false,
			task_id: 'op-rejected-1',
			vm_id: 'vm-1',
			error_code: 'CONFLICT',
			error_message: 'operation already rejected'
		});

		await expect(
			mutateWithRefresh(mutator, {
				patterns: ['vms:'],
				operation: createContext
			})
		).rejects.toMatchObject({
			outcomePhase: 'rejected',
			operationId: 'op-rejected-1',
			code: 'CONFLICT'
		});

		expect(operationOutcomes.byOperationId('op-rejected-1')).toMatchObject({
			phase: 'rejected',
			operationId: 'op-rejected-1',
			errorCode: 'CONFLICT',
			errorMessage: 'operation already rejected',
			targetLabel: 'web-1'
		});
	});

	it('does not include raw accepted-without-reference summaries that claim deletion', async () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: true,
			snapshot_id: 'snap-1',
			summary: 'Snapshot snap-1 deleted'
		});

		await expect(
			mutateWithRefresh(mutator, {
				patterns: ['vms:'],
				allowMissingOperationReference: true,
				operation: {
					action: 'DeleteSnapshot',
					actionLabel: 'Delete snapshot',
					targetKind: 'snapshot',
					targetId: 'snap-1',
					targetLabel: 'vm-1/snap-1'
				}
			})
		).rejects.toMatchObject({ outcomePhase: 'ambiguous', outcomeKey: expect.stringMatching(/^request:\d+$/) });

		expect(successSpy).not.toHaveBeenCalled();
		const [message] = errorSpy.mock.calls[0] as any[];
		expect(message).toContain('no task reference was returned');
		expect(message).toContain('vm-1/snap-1');
		expect(message.toLowerCase()).not.toContain('deleted');
		expect(refreshSpy).toHaveBeenCalledTimes(1);
	});

	it('rejects an explicitly allowed no-task-id contract as ambiguous, not success', async () => {
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: true,
			task_id: null,
			network_id: 'net-1',
			summary: "Creating network 'net'"
		});

		await expect(
			mutateWithRefresh(mutator, {
				patterns: ['networks:'],
				successMessage: 'Network created successfully',
				allowMissingOperationReference: true,
				operation: {
					action: 'CreateNetwork',
					actionLabel: 'Create network',
					targetKind: 'network',
					targetLabel: 'net'
				}
			})
		).rejects.toMatchObject({
			outcomePhase: 'ambiguous',
			outcomeKey: expect.stringMatching(/^request:\d+$/),
			operationId: null
		});

		expect(successSpy).not.toHaveBeenCalled();
		const [message] = errorSpy.mock.calls[0] as any[];
		expect(message).toContain('no task reference was returned');
		expect(message).toContain('net');
		const entry = operationOutcomes.entries[0];
		expect(entry.phase).toBe('ambiguous');
		expect(entry.operationId).toBeNull();
		expect(refreshSpy).toHaveBeenCalledTimes(1);
	});

	it('throws ambiguous but retains refresh-unknown store state when refresh fails without throwOnRefreshFailure', async () => {
		refreshSpy.mockRejectedValue(new Error('inventory unavailable'));
		vi.spyOn(toast, 'success').mockImplementation(() => {});
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: true,
			task_id: null,
			network_id: 'net-1',
			summary: "Creating network 'net'"
		});

		await expect(
			mutateWithRefresh(mutator, {
				patterns: ['networks:'],
				allowMissingOperationReference: true,
				operation: {
					action: 'CreateNetwork',
					actionLabel: 'Create network',
					targetKind: 'network',
					targetLabel: 'net'
				}
			})
		).rejects.toMatchObject({
			outcomePhase: 'refresh-unknown',
			outcomeKey: expect.stringMatching(/^request:\d+$/),
			operationId: null
		});
		expect(operationOutcomes.entries[0]).toMatchObject({
			phase: 'refresh-unknown',
			previousPhase: 'ambiguous',
			refreshError: 'inventory unavailable'
		});
	});

	it('keeps accepted-without-reference non-success and reports refresh-unknown when refresh fails', async () => {
		refreshSpy.mockRejectedValue(new Error('inventory unavailable'));
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: true,
			task_id: null,
			network_id: 'net-1',
			summary: "Creating network 'net'"
		});

		await expect(
			mutateWithRefresh(mutator, {
				patterns: ['networks:'],
				throwOnRefreshFailure: true,
				allowMissingOperationReference: true,
				operation: {
					action: 'CreateNetwork',
					actionLabel: 'Create network',
					targetKind: 'network',
					targetLabel: 'net'
				}
			})
		).rejects.toMatchObject({
			outcomePhase: 'refresh-unknown',
			outcomeKey: expect.stringMatching(/^request:\d+$/),
			operationId: null
		});

		expect(successSpy).not.toHaveBeenCalled();
		expect(errorSpy).toHaveBeenCalledWith(
			expect.stringContaining('State refresh failed'),
			expect.anything()
		);
		expect(operationOutcomes.entries[0]).toMatchObject({
			phase: 'refresh-unknown',
			previousPhase: 'ambiguous',
			operationId: null,
			refreshError: 'inventory unavailable'
		});
	});

	it('reports refresh failure after an accepted operation as refresh-unknown while retaining operation context', async () => {
		refreshSpy.mockRejectedValue(new Error('inventory unavailable'));
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: true,
			task_id: 'op-start-1',
			vm_id: 'vm-1',
			summary: "Starting VM 'web-1'"
		});

		const result = await mutateWithRefresh(mutator, {
			patterns: ['vms:'],
			successMessage: 'VM started successfully',
			operation: {
				action: 'StartVm',
				actionLabel: 'Start VM',
				targetKind: 'vm',
				targetLabel: 'web-1',
				expectOperationReference: true
			}
		});

		expect(result).toMatchObject({ task_id: 'op-start-1' });
		expect(successSpy).not.toHaveBeenCalled();
		expect(errorSpy).toHaveBeenCalledTimes(1);
		const [message, options] = errorSpy.mock.calls[0] as any[];
		expect(message).toContain('State refresh failed after task op-start-1');
		expect(message).toContain('inventory unavailable');
		expect(message).toContain('reconcile before retrying');
		expect(options.action.href).toBe('/tasks/op-start-1');
		const entry = operationOutcomes.byOperationId('op-start-1');
		expect(entry).toMatchObject({
			phase: 'refresh-unknown',
			operationId: 'op-start-1',
			targetLabel: 'web-1',
			refreshError: 'inventory unavailable'
		});
	});

	it('suppresses synchronous success toast and reports refresh-unknown when refresh fails', async () => {
		refreshSpy.mockRejectedValue(new Error('refresh exploded'));
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({ id: 'vm-1' });

		const result = await mutateWithRefresh(mutator, {
			successMessage: 'Quota updated successfully',
			operation: { action: 'UpdateQuota', targetLabel: 'quota-1' }
		});

		expect(result).toEqual({ id: 'vm-1' });
		expect(successSpy).not.toHaveBeenCalled();
		expect(errorSpy).toHaveBeenCalledTimes(1);
		expect(errorSpy.mock.calls[0]?.[0]).toContain('State refresh failed');
		expect(operationOutcomes.entries[0]).toMatchObject({
			phase: 'refresh-unknown',
			refreshError: 'refresh exploded'
		});
	});

	it('can reject with refresh-unknown so callers keep dialog/navigation context', async () => {
		refreshSpy.mockRejectedValue(new Error('inventory unavailable'));
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: true,
			task_id: 'op-opt-in',
			vm_id: 'vm-1',
			summary: "Starting VM 'web-1'"
		});

		let caught: unknown;
		try {
			await mutateWithRefresh(mutator, {
				patterns: ['vms:'],
				throwOnRefreshFailure: true,
				operation: createContext
			});
		} catch (err) {
			caught = err;
		}

		expect(isMutationOutcomeError(caught)).toBe(true);
		expect((caught as any).outcomePhase).toBe('refresh-unknown');
		expect((caught as any).operationId).toBe('op-opt-in');
		expect((caught as any).message).toContain('State refresh failed after task op-opt-in');
		expect(successSpy).not.toHaveBeenCalled();
		expect(errorSpy).toHaveBeenCalledTimes(1);
		expect(operationOutcomes.byOperationId('op-opt-in')).toMatchObject({
			phase: 'refresh-unknown',
			operationId: 'op-opt-in',
			refreshError: 'inventory unavailable'
		});
	});

	it('rejects synchronous refresh-unknown only when the caller opts in', async () => {
		refreshSpy.mockRejectedValue(new Error('refresh exploded'));
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({ id: 'vm-1' });

		await expect(
			mutateWithRefresh(mutator, {
				successMessage: 'Quota updated successfully',
				throwOnRefreshFailure: true,
				operation: { action: 'UpdateQuota', targetLabel: 'quota-1' }
			})
		).rejects.toMatchObject({ outcomePhase: 'refresh-unknown', outcomeKey: expect.stringMatching(/^request:\d+$/) });

		expect(successSpy).not.toHaveBeenCalled();
		expect(operationOutcomes.entries[0]).toMatchObject({
			phase: 'refresh-unknown',
			refreshError: 'refresh exploded',
			targetLabel: 'quota-1'
		});
	});

	it('confirms terminal success only from recorded terminal evidence', async () => {
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: true,
			task_id: 'op-del-done',
			vm_id: 'vm-1',
			recorded_status: 'Succeeded',
			summary: "Deleting VM 'web-1'"
		});

		await mutateWithRefresh(mutator, {
			patterns: ['vms:'],
			successMessage: 'Instance web-1 deleted',
			operation: deleteContext
		});

		expect(successSpy).toHaveBeenCalledTimes(1);
		const [message] = successSpy.mock.calls[0] as any[];
		expect(message).toContain('Completed');
		expect(message).toContain('op-del-done');
		expect(message).toContain('web-1');
		expect(operationOutcomes.byOperationId('op-del-done')?.phase).toBe('terminal-success');
	});

	it('surfaces an already-terminal recorded cancellation as a terminal-cancelled outcome', async () => {
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const infoSpy = vi.spyOn(toast, 'info').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: true,
			task_id: 'op-del-cancelled',
			vm_id: 'vm-1',
			recorded_status: 'Cancelled',
			summary: "Deleting VM 'web-1'"
		});

		await expect(
			mutateWithRefresh(mutator, {
				patterns: ['vms:'],
				operation: deleteContext
			})
		).rejects.toMatchObject({
			outcomePhase: 'terminal-cancelled',
			operationId: 'op-del-cancelled'
		});

		expect(successSpy).not.toHaveBeenCalled();
		expect(infoSpy).toHaveBeenCalledWith(
			expect.stringContaining('Cancelled: Delete VM for web-1'),
			expect.objectContaining({ action: expect.objectContaining({ href: '/tasks/op-del-cancelled' }) })
		);
		expect(operationOutcomes.byOperationId('op-del-cancelled')?.phase).toBe('terminal-cancelled');
	});

	it('surfaces already-terminal recorded failure with code/message and does not resolve as success', async () => {
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: true,
			task_id: 'op-del-failed',
			vm_id: 'vm-1',
			recorded_status: 'Failed',
			error_code: 'DELETE_FAILED',
			error_message: 'disk busy'
		});

		await expect(
			mutateWithRefresh(mutator, {
				patterns: ['vms:'],
				operation: deleteContext
			})
		).rejects.toMatchObject({ outcomePhase: 'terminal-failure' });

		expect(successSpy).not.toHaveBeenCalled();
		const [message] = errorSpy.mock.calls[0] as any[];
		expect(message).toContain('Failed');
		expect(message).toContain('DELETE_FAILED');
		expect(message).toContain('disk busy');
		expect(message).toContain('web-1');
		expect(operationOutcomes.byOperationId('op-del-failed')).toMatchObject({
			phase: 'terminal-failure',
			errorCode: 'DELETE_FAILED',
			errorMessage: 'disk busy'
		});
	});

	it('shows error toast and re-throws when the mutator rejects with a definite HTTP error', async () => {
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const boom = new Error('boom');
		const mutator = vi.fn().mockRejectedValue(boom);

		await expect(mutateWithRefresh(mutator)).rejects.toBe(boom);

		expect(errorSpy).toHaveBeenCalledTimes(1);
		expect(errorSpy).toHaveBeenCalledWith('boom');
		expect(refreshSpy).not.toHaveBeenCalled();
	});

	it('uses errorMessage option as the toast text when the mutator rejects', async () => {
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const mutator = vi.fn().mockRejectedValue(new Error('low-level detail'));

		await expect(
			mutateWithRefresh(mutator, { errorMessage: 'Could not start VM' })
		).rejects.toThrow('low-level detail');

		expect(errorSpy).toHaveBeenCalledWith('Could not start VM');
	});

	it('clears a prior refresh-unknown outcome after a subsequent successful state refresh', async () => {
		refreshSpy.mockRejectedValueOnce(new Error('inventory unavailable'));
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({
			accepted: true,
			task_id: 'op-recover',
			vm_id: 'vm-1',
			summary: "Creating VM 'web-1'"
		});

		await mutateWithRefresh(mutator, {
			patterns: ['vms:'],
			operation: createContext
		});
		expect(operationOutcomes.byOperationId('op-recover')).toMatchObject({
			phase: 'refresh-unknown',
			refreshError: 'inventory unavailable'
		});

		refreshSpy.mockResolvedValue(undefined);
		await mutateWithRefresh(async () => ({ id: 'vm-1' }), { patterns: ['vms:'] });

		expect(operationOutcomes.byOperationId('op-recover')).toMatchObject({
			phase: 'accepted-running',
			refreshError: null
		});
	});

	it('drops the transient submitting placeholder after a synchronous refresh failure recovers', async () => {
		refreshSpy.mockRejectedValueOnce(new Error('refresh exploded'));
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		const mutator = vi.fn().mockResolvedValue({ id: 'vm-1' });

		await mutateWithRefresh(mutator, {
			patterns: ['quotas:'],
			operation: { action: 'UpdateQuota', actionLabel: 'Update quota', targetLabel: 'quota-1' }
		});
		const failed = operationOutcomes.entries[0];
		expect(failed).toMatchObject({
			phase: 'refresh-unknown',
			refreshError: 'refresh exploded'
		});
		expect(failed.previousPhase).not.toBe('submitting');

		refreshSpy.mockResolvedValue(undefined);
		await mutateWithRefresh(async () => ({ id: 'vm-2' }), {
			patterns: ['quotas:'],
			operation: { action: 'UpdateQuota', actionLabel: 'Update quota', targetLabel: 'quota-2' }
		});

		expect(operationOutcomes.byKey(failed.key)).toBeUndefined();
		expect(operationOutcomes.entries.some((entry) => entry.phase === 'submitting')).toBe(false);
		expect(operationOutcomes.entries).toHaveLength(0);
	});
	it('keeps request keys unique across clears and ignores a pending accepted mutation after clear', async () => {
		const infoSpy = vi.spyOn(toast, 'info').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		let resolveMutation!: (value: unknown) => void;
		const pending = mutateWithRefresh(
			() => new Promise((resolve) => { resolveMutation = resolve; }),
			{ patterns: ['vms:'], operation: createContext }
		);
		const oldKey = operationOutcomes.entries[0].key;
		expect(oldKey).toMatch(/^request:\d+$/);

		operationOutcomes.clear();
		const newKey = operationOutcomes.begin({ action: 'StartVm', targetLabel: 'web-1' });
		expect(newKey).not.toBe(oldKey);

		resolveMutation({ accepted: true, task_id: 'op-late', vm_id: 'vm-1' });
		await pending;

		expect(operationOutcomes.byKey(oldKey)).toBeUndefined();
		expect(operationOutcomes.byKey(newKey)?.phase).toBe('submitting');
		expect(operationOutcomes.entries).toHaveLength(1);
		expect(infoSpy).not.toHaveBeenCalled();
		expect(errorSpy).not.toHaveBeenCalled();
		expect(successSpy).not.toHaveBeenCalled();
		expect(refreshSpy).not.toHaveBeenCalled();
	});

	it('does not repopulate rejected or ambiguous outcomes when a pending mutation fails after clear', async () => {
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		let rejectHttp!: (error: unknown) => void;
		const httpPending = mutateWithRefresh(
			() => new Promise((_, reject) => { rejectHttp = reject; }),
			{ patterns: ['vms:'], operation: createContext, errorMessage: 'Create failed' }
		);
		operationOutcomes.clear();
		const httpError = new FakeBffError('late failure', 500, 'LATE');
		rejectHttp(httpError);
		await expect(httpPending).rejects.toBe(httpError);
		expect(operationOutcomes.entries).toEqual([]);
		expect(errorSpy).not.toHaveBeenCalled();

		let rejectNetwork!: (error: unknown) => void;
		const networkPending = mutateWithRefresh(
			() => new Promise((_, reject) => { rejectNetwork = reject; }),
			{ patterns: ['vms:'], operation: createContext }
		);
		operationOutcomes.clear();
		rejectNetwork(new FakeBffError('Request timed out', 0, 'TIMEOUT'));
		await expect(networkPending).rejects.toMatchObject({ outcomePhase: 'ambiguous' });
		expect(operationOutcomes.entries).toEqual([]);
		expect(errorSpy).not.toHaveBeenCalled();
		expect(refreshSpy).not.toHaveBeenCalled();
	});

	it('does not record refresh-unknown when the session clears during an accepted mutation refresh', async () => {
		const infoSpy = vi.spyOn(toast, 'info').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		let markStarted!: () => void;
		const refreshStarted = new Promise<void>((resolve) => { markStarted = resolve; });
		let rejectRefresh!: (error: unknown) => void;
		refreshSpy.mockImplementation(() => {
			markStarted();
			return new Promise((_, reject) => { rejectRefresh = reject; });
		});
		const pending = mutateWithRefresh(
			async () => ({
				accepted: true,
				task_id: 'op-late-refresh',
				vm_id: 'vm-1',
				summary: "Starting VM 'web-1'"
			}),
			{ patterns: ['vms:'], operation: createContext }
		);
		await refreshStarted;
		expect(operationOutcomes.byOperationId('op-late-refresh')).toBeTruthy();

		operationOutcomes.clear();
		rejectRefresh(new Error('inventory unavailable'));
		await pending;

		expect(operationOutcomes.entries).toEqual([]);
		expect(errorSpy).not.toHaveBeenCalled();
		expect(infoSpy).toHaveBeenCalledTimes(1);
	});

});

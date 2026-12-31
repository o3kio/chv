import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({ PUBLIC_CHV_API_BASE_URL: '' }));
vi.mock('$app/navigation', () => ({ goto: vi.fn(), refreshAll: vi.fn() }));
vi.mock('#lib/bff/tasks.ts', () => ({ getTask: vi.fn() }));

import { getTask } from '#lib/bff/tasks.ts';
import { OperationOutcomeStore } from './operation-outcome.svelte';
import { toast } from './toast.svelte';
import { normalizeMutationResponse } from '#lib/webui/operation-outcome.ts';

function accept(store: OperationOutcomeStore, opId: string) {
	const context = {
		action: 'CreateVm',
		actionLabel: 'Create VM',
		targetKind: 'vm',
		targetId: 'vm-1',
		targetLabel: 'web-1',
		expectOperationReference: true
	};
	const normalized = normalizeMutationResponse({ accepted: true, task_id: opId, vm_id: 'vm-1' }, context);
	return store.recordAccepted(context, normalized, { vm_id: 'vm-1' });
}

describe('OperationOutcomeStore', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		vi.mocked(getTask).mockReset();
		toast.clear();
	});

	it('separates submitting, accepted-running and terminal success states', () => {
		const infoSpy = vi.spyOn(toast, 'info').mockImplementation(() => {});
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		const key = store.begin({ action: 'CreateVm', actionLabel: 'Create VM', targetLabel: 'web-1' });
		expect(store.byKey(key)?.phase).toBe('submitting');
		accept(store, 'op-1');
		expect(store.byOperationId('op-1')?.phase).toBe('accepted-running');
		expect(infoSpy).toHaveBeenCalledTimes(1);

		store.recordTerminalTask({
			task_id: 'op-1',
			status: 'Succeeded',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});

		const entry = store.byOperationId('op-1');
		expect(entry?.phase).toBe('terminal-success');
		expect(entry?.targetLabel).toBe('web-1');
		expect(successSpy).toHaveBeenCalledTimes(1);
		expect(successSpy.mock.calls[0]?.[0]).toContain('Completed');
		expect(successSpy.mock.calls[0]?.[0]).toContain('op-1');
	});

	it('deduplicates duplicate terminal events across repeated delivery', () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		accept(store, 'op-1');
		const task = {
			task_id: 'op-1',
			status: 'Succeeded',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		};

		store.recordTerminalTask(task);
		store.recordTerminalTask(task);
		store.recordTerminalTask({ ...task, status: 'Completed' });

		expect(successSpy).toHaveBeenCalledTimes(1);
	});

	it('deduplicates repeated terminal failure notifications as well as success', () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		accept(store, 'op-fail');
		const task = {
			task_id: 'op-fail',
			status: 'Rejected',
			summary: 'StartVm',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			error_code: 'AGENT_REJECTED',
			error_message: 'boot refused'
		};

		store.recordTerminalTask(task);
		store.recordTerminalTask({ ...task, status: 'Failed' });

		expect(store.byOperationId('op-fail')?.phase).toBe('terminal-failure');
		const matchingToasts = toast.toasts.filter((t) => t.key === 'op:op-fail');
		expect(matchingToasts).toHaveLength(1);
		expect(matchingToasts[0]?.message).toContain('Failed');
		expect(matchingToasts[0]?.message).toContain('AGENT_REJECTED');
		expect(matchingToasts[0]?.message).toContain('boot refused');
	});

	it('treats an explicit recorded cancellation replay as terminal-cancelled evidence', () => {
		const infoSpy = vi.spyOn(toast, 'info').mockImplementation(() => {});
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		const context = {
			action: 'CreateVm',
			actionLabel: 'Create VM',
			targetKind: 'vm',
			targetId: 'vm-1',
			targetLabel: 'web-1',
			expectOperationReference: true
		};
		const normalized = normalizeMutationResponse(
			{
				accepted: true,
				task_id: 'op-cancel',
				vm_id: 'vm-1',
				recorded_status: 'Cancelled',
				error_code: 'OPERATOR_CANCELLED',
				error_message: 'cancelled by operator'
			},
			context
		);
		store.recordAccepted(context, normalized, { vm_id: 'vm-1' });

		const entry = store.byOperationId('op-cancel');
		expect(entry).toMatchObject({
			phase: 'terminal-cancelled',
			recordedStatus: 'Cancelled',
			errorCode: 'OPERATOR_CANCELLED',
			errorMessage: 'cancelled by operator',
			targetLabel: 'web-1'
		});
		expect(successSpy).not.toHaveBeenCalled();
		expect(infoSpy).toHaveBeenCalledTimes(1);
		const message = infoSpy.mock.calls[0]?.[0] as string;
		expect(message).toContain('Cancelled');
		expect(message).toContain('OPERATOR_CANCELLED');
		expect(message).toContain('cancelled by operator');
	});

	it('retains recorded failure code, message and target from terminal task evidence', () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		accept(store, 'op-start');
		store.recordTerminalTask({
			task_id: 'op-start',
			status: 'Failed',
			summary: 'StartVm',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			error_code: 'UNSUPPORTED_BY_AGENT',
			error_message: 'boot refused'
		});

		const entry = store.byOperationId('op-start');
		expect(entry).toMatchObject({
			phase: 'terminal-failure',
			errorCode: 'UNSUPPORTED_BY_AGENT',
			errorMessage: 'boot refused',
			targetId: 'vm-1',
			targetLabel: 'web-1'
		});
		expect(errorSpy).toHaveBeenCalledTimes(1);
		const message = errorSpy.mock.calls[0]?.[0] as string;
		expect(message).toContain('Failed');
		expect(message).toContain('UNSUPPORTED_BY_AGENT');
		expect(message).toContain('boot refused');
		expect(message).toContain('web-1');
	});

	it('keeps a terminal success when a later refresh fails and surfaces the refresh error separately', () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		accept(store, 'op-1');
		store.recordTerminalTask({
			task_id: 'op-1',
			status: 'Succeeded',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});

		store.recordRefreshUnknown(
			{ action: 'CreateVm', actionLabel: 'Create VM', targetLabel: 'web-1' },
			'op-1',
			'inventory 503'
		);

		expect(store.byOperationId('op-1')).toMatchObject({
			phase: 'terminal-success',
			refreshError: 'inventory 503'
		});
		expect(successSpy).toHaveBeenCalledTimes(1);
		expect(errorSpy).toHaveBeenCalledTimes(1);
		expect((errorSpy.mock.calls[0]?.[1] as any)?.key).toBe('op:op-1:refresh');
	});

	it('preserves partial online resize RetryPending cause on reconcile without terminal success', async () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		vi.mocked(getTask).mockResolvedValue({
			detail: {
				task_id: 'op-resize',
				status: 'RetryPending',
				operation: 'ResizeVolume',
				resource_kind: 'volume',
				resource_id: 'vol-online',
				error_code: 'RESIZE_STORAGE_GROWN_DEVICE_PENDING',
				error_message:
					'online resize storage is grown and the device resize is pending; retrying the same operation id',
				actor: 'webui',
				started_unix_ms: 1
			}
		});
		const store = new OperationOutcomeStore();
		const context = {
			action: 'ResizeVolume',
			actionLabel: 'Resize disk online',
			targetKind: 'volume',
			targetId: 'vol-online',
			targetLabel: 'data-disk',
			expectOperationReference: true
		};
		const normalized = normalizeMutationResponse(
			{ accepted: true, task_id: 'op-resize', volume_id: 'vol-online' },
			context
		);
		store.recordAccepted(context, normalized, { volume_id: 'vol-online' });

		const entry = await store.reconcile('op-resize', 'token');

		expect(successSpy).not.toHaveBeenCalled();
		expect(errorSpy).not.toHaveBeenCalled();
		expect(entry).toMatchObject({
			phase: 'accepted-running',
			recordedStatus: 'RetryPending',
			errorCode: 'RESIZE_STORAGE_GROWN_DEVICE_PENDING',
			errorMessage:
				'online resize storage is grown and the device resize is pending; retrying the same operation id'
		});
	});

	it('reconciles via the task GET API and confirms terminal state after route changes', async () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		vi.mocked(getTask).mockResolvedValue({
			detail: {
				task_id: 'op-1',
				status: 'Succeeded',
				operation: 'CreateVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				actor: 'webui',
				started_unix_ms: 1,
				finished_unix_ms: 2
			}
		});
		const store = new OperationOutcomeStore();
		accept(store, 'op-1');

		await store.reconcile('op-1', 'token');

		expect(getTask).toHaveBeenCalledWith({ task_id: 'op-1' }, 'token');
		expect(store.byOperationId('op-1')?.phase).toBe('terminal-success');
		expect(successSpy).toHaveBeenCalledTimes(1);
	});

	it('reconciles a refresh-unknown entry from task GET and does not downgrade a terminal entry', async () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const successSpy = vi.spyOn(toast, 'success').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		accept(store, 'op-1');
		store.recordRefreshUnknown(
			{ action: 'CreateVm', actionLabel: 'Create VM', targetLabel: 'web-1' },
			'op-1',
			'inventory 503'
		);
		vi.mocked(getTask).mockResolvedValue({
			detail: {
				task_id: 'op-1',
				status: 'Succeeded',
				operation: 'CreateVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				actor: 'webui',
				started_unix_ms: 1,
				finished_unix_ms: 2
			}
		});

		await store.reconcile('op-1', 'token');
		expect(store.byOperationId('op-1')).toMatchObject({
			phase: 'terminal-success',
			refreshError: null
		});
		expect(successSpy).toHaveBeenCalledTimes(1);
		expect(errorSpy).toHaveBeenCalledTimes(1);

		// A later stale/non-terminal GET response must not un-confirm terminal state.
		vi.mocked(getTask).mockResolvedValue({
			detail: {
				task_id: 'op-1',
				status: 'Running',
				operation: 'CreateVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				actor: 'webui',
				started_unix_ms: 1
			}
		});
		await store.reconcile('op-1', 'token');
		expect(store.byOperationId('op-1')?.phase).toBe('terminal-success');
	});

	it('does not downgrade a terminal task event that arrives before the accepted response', () => {
		const infoSpy = vi.spyOn(toast, 'info').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		const context = {
			action: 'CreateVm',
			actionLabel: 'Create VM',
			targetKind: 'vm',
			targetId: 'vm-1',
			targetLabel: 'web-1',
			expectOperationReference: true
		};
		const requestKey = store.begin(context);
		store.recordTerminalTask({
			task_id: 'op-race',
			status: 'Succeeded',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});
		expect(store.byOperationId('op-race')?.phase).toBe('terminal-success');

		const normalized = normalizeMutationResponse(
			{ accepted: true, task_id: 'op-race', vm_id: 'vm-1' },
			context
		);
		const entry = store.recordAccepted(context, normalized, { vm_id: 'vm-1' }, requestKey);

		expect(entry?.phase).toBe('terminal-success');
		expect(store.byKey(requestKey)).toBeUndefined();
		expect(store.byOperationId('op-race')).toMatchObject({
			phase: 'terminal-success',
			actionLabel: 'Create VM',
			targetId: 'vm-1',
			targetLabel: 'web-1'
		});
		expect(infoSpy).not.toHaveBeenCalled();
		const matchingToasts = toast.toasts.filter((t) => t.key === 'op:op-race');
		expect(matchingToasts).toHaveLength(1);
		expect(matchingToasts[0]?.message).toContain('Create VM');
		expect(matchingToasts[0]?.message).toContain('web-1');
	});

	it('cleans the pending request key on duplicate terminal delivery even without a recorded status', () => {
		const infoSpy = vi.spyOn(toast, 'info').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		const context = { action: 'CreateVm', actionLabel: 'Create VM', targetLabel: 'web-1' };
		const normalized = {
			disposition: 'operation' as const,
			accepted: true,
			operation: { operationId: 'op-dup-null' },
			recordedState: 'terminal-failure' as const
		};
		store.recordAccepted(context, normalized);
		expect(store.byOperationId('op-dup-null')).toMatchObject({
			phase: 'terminal-failure',
			recordedStatus: null
		});
		const requestKey = store.begin(context);

		const duplicate = store.recordAccepted(
			context,
			{ ...normalized, recordedState: 'terminal-failure' },
			undefined,
			requestKey
		);

		expect(duplicate?.phase).toBe('terminal-failure');
		expect(store.byKey(requestKey)).toBeUndefined();
		expect(infoSpy).not.toHaveBeenCalled();
		expect(errorSpy).toHaveBeenCalledTimes(1);
	});

	it('leaves the existing outcome intact when reconciliation fails', async () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		accept(store, 'op-1');
		store.recordRefreshUnknown(
			{ action: 'CreateVm', actionLabel: 'Create VM', targetLabel: 'web-1' },
			'op-1',
			'inventory 503'
		);
		vi.mocked(getTask).mockRejectedValue(new Error('task api unavailable'));

		await expect(store.reconcile('op-1', 'token')).rejects.toThrow('task api unavailable');

		expect(store.byOperationId('op-1')).toMatchObject({
			phase: 'refresh-unknown',
			operationId: 'op-1',
			targetLabel: 'web-1',
			refreshError: 'inventory 503'
		});
	});

	it('merges late terminal cause into an already-notified terminal replay without duplicating the toast', () => {
		const store = new OperationOutcomeStore();
		const context = {
			action: 'CreateVm',
			actionLabel: 'Create VM',
			targetKind: 'vm',
			targetId: 'vm-1',
			targetLabel: 'web-1',
			expectOperationReference: true
		};
		const normalized = normalizeMutationResponse(
			{ accepted: true, task_id: 'op-late-cause', vm_id: 'vm-1', recorded_status: 'Failed' },
			context
		);
		store.recordAccepted(context, normalized, { vm_id: 'vm-1' });
		expect(store.byOperationId('op-late-cause')).toMatchObject({
			phase: 'terminal-failure',
			errorCode: null,
			errorMessage: null
		});

		store.recordTerminalTask({
			task_id: 'op-late-cause',
			status: 'Failed',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			error_code: 'EGRESS_FAILED',
			error_message: 'disk busy'
		});

		const entry = store.byOperationId('op-late-cause');
		expect(entry).toMatchObject({
			phase: 'terminal-failure',
			recordedStatus: 'Failed',
			errorCode: 'EGRESS_FAILED',
			errorMessage: 'disk busy',
			targetLabel: 'web-1'
		});
		expect(entry?.message).toContain('EGRESS_FAILED');
		expect(entry?.message).toContain('disk busy');
		const matchingToasts = toast.toasts.filter((t) => t.key === 'op:op-late-cause');
		expect(matchingToasts).toHaveLength(1);
		expect(matchingToasts[0]?.message).toContain('EGRESS_FAILED');
		expect(matchingToasts[0]?.message).toContain('disk busy');
	});

	it('retains cause and idempotency details when terminal evidence arrives before the HTTP response', () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		const context = {
			action: 'CreateVm',
			actionLabel: 'Create VM',
			targetKind: 'vm',
			targetId: 'vm-1',
			targetLabel: 'web-1',
			expectOperationReference: true
		};
		const requestKey = store.begin(context);
		store.recordTerminalTask({
			task_id: 'op-race-detail',
			status: 'Failed',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-1',
			error_code: 'ORIGINAL',
			error_message: 'original cause'
		});
		const normalized = normalizeMutationResponse(
			{
				accepted: true,
				task_id: 'op-race-detail',
				vm_id: 'vm-1',
				error_code: 'HTTP_REPLAY_CODE',
				error_message: 'http replay cause',
				next_refresh_path: '/api/v1/tasks/op-race-detail',
				retried_after: 'op-previous'
			},
			context
		);
		const entry = store.recordAccepted(context, normalized, { vm_id: 'vm-1' }, requestKey);

		expect(entry).toMatchObject({
			phase: 'terminal-failure',
			recordedStatus: 'Failed',
			errorCode: 'HTTP_REPLAY_CODE',
			errorMessage: 'http replay cause',
			nextRefreshPath: '/api/v1/tasks/op-race-detail',
			retriedAfter: 'op-previous',
			targetLabel: 'web-1'
		});
		expect(entry?.message).toContain('HTTP_REPLAY_CODE');
		expect(entry?.message).toContain('http replay cause');
		expect(entry?.message).toContain('web-1');
		expect(store.byKey(requestKey)).toBeUndefined();
		const matchingToasts = toast.toasts.filter((t) => t.key === 'op:op-race-detail');
		expect(matchingToasts).toHaveLength(1);
		expect(matchingToasts[0]?.message).toContain('HTTP_REPLAY_CODE');
		expect(matchingToasts[0]?.message).toContain('http replay cause');
		expect(matchingToasts[0]?.message).toContain('web-1');
	});

	it('refreshes the keyed terminal toast when late HTTP context enriches label and target', () => {
		const store = new OperationOutcomeStore();
		const context = {
			action: 'CreateVm',
			actionLabel: 'Create VM',
			targetKind: 'vm',
			targetId: 'vm-1',
			targetLabel: 'web-1',
			expectOperationReference: true
		};
		const requestKey = store.begin(context);
		store.recordTerminalTask({
			task_id: 'op-context',
			status: 'Failed',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});
		const before = toast.toasts.filter((t) => t.key === 'op:op-context');
		expect(before).toHaveLength(1);
		expect(before[0]?.message).not.toContain('Create VM');
		expect(before[0]?.message).not.toContain('web-1');

		const normalized = normalizeMutationResponse(
			{ accepted: true, task_id: 'op-context', vm_id: 'vm-1' },
			context
		);
		const entry = store.recordAccepted(context, normalized, { vm_id: 'vm-1' }, requestKey);

		expect(entry?.message).toContain('Create VM');
		expect(entry?.message).toContain('web-1');
		const matchingToasts = toast.toasts.filter((t) => t.key === 'op:op-context');
		expect(matchingToasts).toHaveLength(1);
		expect(matchingToasts[0]?.message).toContain('Create VM');
		expect(matchingToasts[0]?.message).toContain('web-1');
	});

	it('retains authoritative terminal recorded status when a legacy accepted response arrives late', () => {
		const store = new OperationOutcomeStore();
		const context = {
			action: 'CreateVm',
			actionLabel: 'Create VM',
			targetKind: 'vm',
			targetId: 'vm-1',
			targetLabel: 'web-1',
			expectOperationReference: true
		};
		const requestKey = store.begin(context);
		store.recordTerminalTask({
			task_id: 'op-stale-status',
			status: 'Succeeded',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});
		const normalized = normalizeMutationResponse(
			{ task_id: 'op-stale-status', status: 'Accepted', vm_id: 'vm-1' },
			context
		);
		expect(normalized.recordedStatus).toBe('Accepted');

		const entry = store.recordAccepted(context, normalized, { vm_id: 'vm-1' }, requestKey);

		expect(entry).toMatchObject({
			phase: 'terminal-success',
			recordedStatus: 'Succeeded'
		});
		expect(entry?.message).not.toContain('recorded status: Accepted');
		const matchingToasts = toast.toasts.filter((t) => t.key === 'op:op-stale-status');
		expect(matchingToasts).toHaveLength(1);
		expect(matchingToasts[0]?.message).not.toContain('recorded status: Accepted');
	});

	it('ignores a non-terminal recorded status when recordTerminalOutcome enriches a terminal entry', () => {
		const store = new OperationOutcomeStore();
		const context = {
			action: 'CreateVm',
			actionLabel: 'Create VM',
			targetKind: 'vm',
			targetId: 'vm-1',
			targetLabel: 'web-1',
			expectOperationReference: true
		};
		const normalized = normalizeMutationResponse(
			{
				accepted: true,
				task_id: 'op-terminal-guard',
				vm_id: 'vm-1',
				recorded_status: 'Failed'
			},
			context
		);
		store.recordAccepted(context, normalized, { vm_id: 'vm-1' });
		store.recordAccepted(
			context,
			{
				...normalized,
				recordedStatus: 'Accepted',
				operation: { ...normalized.operation, operationId: 'op-terminal-guard', recordedStatus: 'Accepted' }
			},
			{ vm_id: 'vm-1' }
		);

		expect(store.byOperationId('op-terminal-guard')).toMatchObject({
			phase: 'terminal-failure',
			recordedStatus: 'Failed'
		});
		expect(store.byOperationId('op-terminal-guard')?.message).not.toContain(
			'recorded status: Accepted'
		);
	});

	it('retains idempotency metadata for accepted-without-reference outcomes through refresh failures', () => {
		const store = new OperationOutcomeStore();
		const context = {
			action: 'CreateNetwork',
			actionLabel: 'Create network',
			targetKind: 'network',
			targetId: 'net-1',
			targetLabel: 'net',
			allowMissingOperationReference: true
		};
		const raw = {
			accepted: true,
			task_id: null,
			network_id: 'net-1',
			recorded_status: 'Accepted',
			next_refresh_path: '/api/v1/tasks/unknown',
			retried_after: 'op-previous'
		};
		const normalized = normalizeMutationResponse(raw, context);
		expect(normalized.disposition).toBe('accepted-without-reference');

		const accepted = store.recordAcceptedWithoutReference(context, normalized, raw);
		expect(accepted).toMatchObject({
			phase: 'ambiguous',
			operationId: null,
			recordedStatus: 'Accepted',
			nextRefreshPath: '/api/v1/tasks/unknown',
			retriedAfter: 'op-previous'
		});

		store.recordRefreshUnknown(context, null, 'inventory 503', accepted?.key);
		expect(store.byKey(accepted?.key)).toMatchObject({
			phase: 'refresh-unknown',
			recordedStatus: 'Accepted',
			nextRefreshPath: '/api/v1/tasks/unknown',
			retriedAfter: 'op-previous',
			refreshError: 'inventory 503'
		});
	});

	it('preserves nextRefreshPath and retriedAfter when refresh fails after acceptance', () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		const context = {
			action: 'CreateVm',
			actionLabel: 'Create VM',
			targetKind: 'vm',
			targetId: 'vm-1',
			targetLabel: 'web-1',
			expectOperationReference: true
		};
		const normalized = normalizeMutationResponse(
			{
				accepted: true,
				task_id: 'op-refresh-keep',
				vm_id: 'vm-1',
				next_refresh_path: '/api/v1/tasks/op-refresh-keep',
				retried_after: 'op-previous'
			},
			context
		);
		store.recordAccepted(context, normalized, { vm_id: 'vm-1' });
		store.recordRefreshUnknown(context, 'op-refresh-keep', 'inventory 503');

		expect(store.byOperationId('op-refresh-keep')).toMatchObject({
			phase: 'refresh-unknown',
			nextRefreshPath: '/api/v1/tasks/op-refresh-keep',
			retriedAfter: 'op-previous',
			refreshError: 'inventory 503'
		});
	});

	it('merges existing and normalized metadata when recording ambiguity', () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		const context = {
			action: 'CreateVm',
			actionLabel: 'Create VM',
			targetKind: 'vm',
			targetId: 'vm-1',
			targetLabel: 'web-1',
			expectOperationReference: true
		};
		const key = store.begin(context);
		store.recordRefreshUnknown(context, null, 'refresh exploded', key);
		store.recordAmbiguous(context, 'initial reason', key, undefined, {
			errorCode: 'NET_TIMEOUT',
			errorMessage: 'specific timeout detail',
			recordedStatus: 'Accepted',
			nextRefreshPath: '/api/v1/tasks/op-ambiguous',
			retriedAfter: 'op-previous'
		});
		const entry = store.recordAmbiguous(context, 'generic ambiguity reason', key);

		expect(entry).toMatchObject({
			phase: 'ambiguous',
			operationId: null,
			refreshError: 'refresh exploded',
			errorCode: 'NET_TIMEOUT',
			errorMessage: 'specific timeout detail',
			recordedStatus: 'Accepted',
			nextRefreshPath: '/api/v1/tasks/op-ambiguous',
			retriedAfter: 'op-previous',
			targetId: 'vm-1',
			targetLabel: 'web-1'
		});
		expect(entry.message).toContain('[NET_TIMEOUT]');
		expect(entry.message).toContain('specific timeout detail');
		expect(errorSpy).toHaveBeenLastCalledWith(
			expect.stringContaining('[NET_TIMEOUT]'),
			expect.objectContaining({ key })
		);
	});

	it('reports refresh-unknown without dropping accepted operation reference', () => {
		vi.spyOn(toast, 'info').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		accept(store, 'op-1');
		store.recordRefreshUnknown(
			{ action: 'CreateVm', actionLabel: 'Create VM', targetLabel: 'web-1' },
			'op-1',
			'inventory 503'
		);
		const entry = store.byOperationId('op-1');
		expect(entry).toMatchObject({
			phase: 'refresh-unknown',
			operationId: 'op-1',
			targetLabel: 'web-1',
			refreshError: 'inventory 503'
		});
		expect((errorSpy.mock.calls[0]?.[1] as any)?.action.href).toBe('/tasks/op-1');
	});

	it('clears terminal refresh errors and the keyed refresh toast after a successful state refresh', () => {
		const store = new OperationOutcomeStore();
		accept(store, 'op-1');
		store.recordTerminalTask({
			task_id: 'op-1',
			status: 'Succeeded',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});
		store.recordRefreshUnknown(
			{ action: 'CreateVm', actionLabel: 'Create VM', targetLabel: 'web-1' },
			'op-1',
			'inventory 503'
		);

		expect(store.byOperationId('op-1')).toMatchObject({
			phase: 'terminal-success',
			refreshError: 'inventory 503'
		});
		expect(toast.toasts.find((t) => t.key === 'op:op-1:refresh')).toBeTruthy();

		store.recordRefreshSuccess();

		expect(store.byOperationId('op-1')).toMatchObject({
			phase: 'terminal-success',
			refreshError: null
		});
		expect(toast.toasts.find((t) => t.key === 'op:op-1:refresh')).toBeUndefined();
		expect(toast.toasts.find((t) => t.key === 'op:op-1')?.type).toBe('success');
	});

	it('clears refresh-error state and keyed toast when reconciliation confirms a terminal outcome', async () => {
		const store = new OperationOutcomeStore();
		accept(store, 'op-1');
		store.recordRefreshUnknown(
			{ action: 'CreateVm', actionLabel: 'Create VM', targetLabel: 'web-1' },
			'op-1',
			'inventory 503'
		);
		expect(store.byOperationId('op-1')).toMatchObject({
			phase: 'refresh-unknown',
			refreshError: 'inventory 503'
		});
		expect(toast.toasts.find((t) => t.key === 'op:op-1')?.type).toBe('error');
		vi.mocked(getTask).mockResolvedValue({
			detail: {
				task_id: 'op-1',
				status: 'Succeeded',
				operation: 'CreateVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				actor: 'webui',
				started_unix_ms: 1,
				finished_unix_ms: 2
			}
		});

		await store.reconcile('op-1', 'token');

		expect(store.byOperationId('op-1')).toMatchObject({
			phase: 'terminal-success',
			refreshError: null
		});
		expect(toast.toasts.find((t) => t.key === 'op:op-1:refresh')).toBeUndefined();
		expect(toast.toasts.find((t) => t.key === 'op:op-1')?.type).toBe('success');
	});

	it('restores accepted-running state and dismisses the refresh toast after a later state refresh succeeds', () => {
		const store = new OperationOutcomeStore();
		accept(store, 'op-1');
		store.recordRefreshUnknown(
			{ action: 'CreateVm', actionLabel: 'Create VM', targetLabel: 'web-1' },
			'op-1',
			'inventory 503'
		);
		expect(store.byOperationId('op-1')).toMatchObject({
			phase: 'refresh-unknown',
			refreshError: 'inventory 503'
		});
		expect(toast.toasts.find((t) => t.key === 'op:op-1')?.type).toBe('error');

		store.recordRefreshSuccess();

		const entry = store.byOperationId('op-1');
		expect(entry).toMatchObject({
			phase: 'accepted-running',
			refreshError: null
		});
		expect(entry?.message).toContain('Create VM accepted');
		expect(toast.toasts.find((t) => t.key === 'op:op-1')).toBeUndefined();
	});

	it('scopes refresh recovery to the failed refresh scope instead of clearing every entry', () => {
		const store = new OperationOutcomeStore();
		const context = {
			action: 'CreateVm',
			actionLabel: 'Create VM',
			targetKind: 'vm',
			targetId: 'vm-1',
			targetLabel: 'web-1',
			expectOperationReference: true
		};
		const vmScope = { patterns: ['vms:'], sidebar: true, detailId: 'vm-1' };
		const networkScope = { patterns: ['networks:'], sidebar: true };
		accept(store, 'op-vm');
		accept(store, 'op-network');
		store.recordRefreshUnknown(
			context,
			'op-vm',
			'inventory 503 for vms',
			undefined,
			undefined,
			vmScope
		);
		store.recordRefreshUnknown(
			context,
			'op-network',
			'inventory 503 for networks',
			undefined,
			undefined,
			networkScope
		);

		store.recordRefreshSuccess(vmScope);

		expect(store.byOperationId('op-vm')).toMatchObject({
			phase: 'accepted-running',
			refreshError: null
		});
		expect(store.byOperationId('op-network')).toMatchObject({
			phase: 'refresh-unknown',
			refreshError: 'inventory 503 for networks'
		});
		expect(toast.toasts.find((t) => t.key === 'op:op-vm')).toBeUndefined();
		expect(toast.toasts.find((t) => t.key === 'op:op-network')?.type).toBe('error');

		// A successful refresh that skips the sidebar or a different detail id
		// does not prove the failed inventory/detail refresh recovered either.
		store.recordRefreshSuccess({ patterns: ['networks:'], sidebar: false });
		expect(store.byOperationId('op-network')).toMatchObject({
			phase: 'refresh-unknown',
			refreshError: 'inventory 503 for networks'
		});

		store.recordRefreshSuccess(networkScope);
		expect(store.byOperationId('op-network')).toMatchObject({
			phase: 'accepted-running',
			refreshError: null
		});
		expect(toast.toasts.find((t) => t.key === 'op:op-network')).toBeUndefined();
	});

	it('never restores the transient submitting phase after a synchronous refresh failure recovers', () => {
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		const context = {
			action: 'UpdateQuota',
			actionLabel: 'Update quota',
			targetLabel: 'quota-1'
		};
		const scope = { patterns: ['quotas:'], sidebar: true };
		const key = store.begin(context);
		expect(store.byKey(key)?.phase).toBe('submitting');

		const entry = store.recordRefreshUnknown(
			context,
			null,
			'refresh exploded',
			key,
			undefined,
			scope
		);
		expect(entry).toMatchObject({
			phase: 'refresh-unknown',
			refreshError: 'refresh exploded'
		});
		expect(entry.previousPhase).not.toBe('submitting');
		expect(entry.previousPhase).toBeNull();

		store.recordRefreshSuccess(scope);

		expect(store.byKey(key)).toBeUndefined();
		expect(store.entries.some((candidate) => candidate.phase === 'submitting')).toBe(false);
	});

	it('restores ambiguous outcomes after refresh recovery without leaving an empty refresh-unknown entry', () => {
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		const context = {
			action: 'CreateNetwork',
			actionLabel: 'Create network',
			targetKind: 'network',
			targetId: 'net-1',
			targetLabel: 'net',
			allowMissingOperationReference: true
		};
		const raw = {
			accepted: true,
			task_id: null,
			network_id: 'net-1',
			recorded_status: 'Accepted'
		};
		const normalized = normalizeMutationResponse(raw, context);
		const accepted = store.recordAcceptedWithoutReference(context, normalized, raw);
		const scope = { patterns: ['networks:'], sidebar: true };
		store.recordRefreshUnknown(context, null, 'inventory 503', accepted?.key, undefined, scope);
		expect(store.byKey(accepted?.key)).toMatchObject({
			phase: 'refresh-unknown',
			previousPhase: 'ambiguous',
			refreshError: 'inventory 503'
		});

		store.recordRefreshSuccess(scope);

		const recovered = store.byKey(accepted?.key);
		expect(recovered).toMatchObject({
			phase: 'ambiguous',
			operationId: null,
			refreshError: null
		});
		expect(
			store.entries.some(
				(candidate) => candidate.phase === 'refresh-unknown' && !candidate.refreshError
			)
		).toBe(false);
	});
	it('ignores an in-flight reconcile after clear and keeps request keys unique across clears', async () => {
		const infoSpy = vi.spyOn(toast, 'info').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const store = new OperationOutcomeStore();
		const oldKey = store.begin({ action: 'CreateVm', targetLabel: 'web-1' });
		store.clear();
		const newKey = store.begin({ action: 'StartVm', targetLabel: 'web-1' });
		expect(newKey).not.toBe(oldKey);
		store.discard(oldKey);
		expect(store.byKey(newKey)?.phase).toBe('submitting');

		accept(store, 'op-race');
		let resolveGet!: (value: unknown) => void;
		vi.mocked(getTask).mockImplementation(
			() => new Promise((resolve) => { resolveGet = resolve; }) as never
		);
		const pending = store.reconcile('op-race', 'token');
		store.clear();
		infoSpy.mockClear();
		errorSpy.mockClear();

		resolveGet({
			detail: {
				task_id: 'op-race',
				status: 'Succeeded',
				operation: 'CreateVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				actor: 'webui',
				started_unix_ms: 1,
				finished_unix_ms: 2
			}
		});
		expect(await pending).toBeNull();
		expect(store.entries).toEqual([]);
		expect(infoSpy).not.toHaveBeenCalled();
		expect(errorSpy).not.toHaveBeenCalled();
		// The cleared dedupe set must not suppress a later terminal event.
		expect(
			store.recordTerminalTask({
				task_id: 'op-race',
				status: 'Succeeded',
				summary: 'CreateVm',
				resource_kind: 'vm',
				resource_id: 'vm-1'
			})?.phase
		).toBe('terminal-success');
	});

});

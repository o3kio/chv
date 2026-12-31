import { render, screen, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/bff/tasks.ts', () => ({ getTask: vi.fn() }));
vi.mock('#lib/stores/live-state.svelte.ts', () => ({
	liveState: { invalidateAndRefresh: vi.fn().mockResolvedValue(undefined) }
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn().mockReturnValue('test-token')
}));

import { getTask } from '#lib/bff/tasks.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import { toast } from '#lib/stores/toast.svelte.ts';
import { normalizeMutationResponse } from '#lib/webui/operation-outcome.ts';
import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';

const context = {
	action: 'CreateVm',
	actionLabel: 'Create VM',
	targetKind: 'vm',
	targetId: 'vm-1',
	targetLabel: 'web-1',
	expectOperationReference: true
};

function accept(opId: string) {
	const normalized = normalizeMutationResponse(
		{ accepted: true, task_id: opId, vm_id: 'vm-1' },
		context
	);
	return operationOutcomes.recordAccepted(context, normalized, { vm_id: 'vm-1' });
}

describe('OperationOutcomeNotice', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		vi.mocked(getTask).mockReset();
		vi.mocked(liveState.invalidateAndRefresh).mockReset().mockResolvedValue(undefined);
		operationOutcomes.clear();
		toast.clear();
	});

	afterEach(() => {
		cleanup();
		toast.clear();
	});

	it('presents a RetryPending partial online resize as not success with cause and guidance', async () => {
		const resizeContext = {
			action: 'ResizeVolume',
			actionLabel: 'Resize disk online',
			targetKind: 'volume',
			targetId: 'vol-online',
			targetLabel: 'data-disk',
			expectOperationReference: true
		};
		const normalized = normalizeMutationResponse(
			{ accepted: true, task_id: 'op-resize', volume_id: 'vol-online' },
			resizeContext
		);
		operationOutcomes.recordAccepted(resizeContext, normalized, { volume_id: 'vol-online' });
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
		const { rerender } = render(OperationOutcomeNotice, {
			props: { entry: operationOutcomes.byOperationId('op-resize')! }
		});

		await fireEvent.click(screen.getByTestId('operation-reconcile'));
		await waitFor(() =>
			expect(operationOutcomes.byOperationId('op-resize')?.recordedStatus).toBe('RetryPending')
		);
		const updated = operationOutcomes.byOperationId('op-resize')!;
		await rerender({ entry: updated });

		const notice = screen.getByTestId('operation-outcome');
		expect(notice.getAttribute('data-phase')).toBe('accepted-running');
		expect(notice.textContent).toContain('Partial — device resize pending');
		expect(notice.textContent).not.toContain('Completed');
		expect(notice.textContent).not.toContain('completed successfully');
		expect(screen.getByTestId('operation-error-code').textContent).toBe(
			'RESIZE_STORAGE_GROWN_DEVICE_PENDING'
		);
		expect(screen.getByTestId('operation-error-message').textContent).toContain(
			'device resize is pending'
		);
		expect(screen.getByTestId('operation-guidance').textContent).toContain(
			'Do not treat this as success'
		);
	});

	it('clears a failed reconcile error when SSE advances the entry to terminal success', async () => {
		accept('op-sse');
		operationOutcomes.recordRefreshUnknown(context, 'op-sse', 'inventory 503');
		vi.mocked(getTask).mockRejectedValue(new Error('task api unavailable'));
		const { rerender } = render(OperationOutcomeNotice, {
			props: { entry: operationOutcomes.byOperationId('op-sse')! }
		});

		await fireEvent.click(screen.getByTestId('operation-reconcile'));
		await waitFor(() =>
			expect(screen.getByTestId('operation-reconcile-error').textContent).toMatch(
				/task api unavailable/
			)
		);

		operationOutcomes.recordTerminalTask({
			task_id: 'op-sse',
			status: 'Succeeded',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});
		const updated = operationOutcomes.byOperationId('op-sse')!;
		expect(updated.phase).toBe('terminal-success');
		await rerender({ entry: updated });

		await waitFor(() =>
			expect(screen.queryByTestId('operation-reconcile-error')).toBeNull()
		);
		expect(screen.getByTestId('operation-outcome').getAttribute('data-phase')).toBe(
			'terminal-success'
		);
		expect(screen.queryByTestId('operation-reconcile')).toBeNull();
	});

	it('keeps an actionable refresh control on terminal stale view and clears it after success', async () => {
		accept('op-1');
		operationOutcomes.recordTerminalTask({
			task_id: 'op-1',
			status: 'Succeeded',
			summary: 'CreateVm',
			resource_kind: 'vm',
			resource_id: 'vm-1'
		});
		operationOutcomes.recordRefreshUnknown(context, 'op-1', 'inventory 503');
		const { rerender } = render(OperationOutcomeNotice, {
			props: { entry: operationOutcomes.byOperationId('op-1')! }
		});

		expect(screen.getByTestId('operation-refresh-error').textContent).toMatch(
			/retry the state refresh/i
		);
		expect(screen.getByTestId('operation-refresh-error').textContent).toContain(
			'Displayed data may be stale, so retry the state refresh before relying on it.'
		);
		expect(screen.getByTestId('operation-refresh-error').textContent).not.toContain(
			'[redacted environment dump]'
		);
		expect(screen.queryByTestId('operation-reconcile')).toBeNull();
		expect(screen.getByTestId('operation-refresh')).toBeTruthy();
		expect(toast.toasts.find((t) => t.key === 'op:op-1:refresh')).toBeTruthy();

		await fireEvent.click(screen.getByTestId('operation-refresh'));
		await waitFor(() =>
			expect(liveState.invalidateAndRefresh).toHaveBeenCalledWith(
				expect.objectContaining({ patterns: ['vms:'], sidebar: true, detailId: 'vm-1' })
			)
		);

		const updated = operationOutcomes.byOperationId('op-1')!;
		expect(updated.refreshError).toBeNull();
		expect(toast.toasts.find((t) => t.key === 'op:op-1:refresh')).toBeUndefined();
		await rerender({ entry: updated });

		await waitFor(() => expect(screen.queryByTestId('operation-refresh-error')).toBeNull());
		expect(screen.queryByTestId('operation-refresh')).toBeNull();
	});

	it('triggers a state refresh after reconciliation resolves a stale entry', async () => {
		accept('op-reconcile');
		operationOutcomes.recordRefreshUnknown(context, 'op-reconcile', 'inventory 503');
		vi.mocked(getTask).mockResolvedValue({
			detail: {
				task_id: 'op-reconcile',
				status: 'Succeeded',
				operation: 'CreateVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				actor: 'webui',
				started_unix_ms: 1,
				finished_unix_ms: 2
			}
		});
		const { rerender } = render(OperationOutcomeNotice, {
			props: { entry: operationOutcomes.byOperationId('op-reconcile')! }
		});

		await fireEvent.click(screen.getByTestId('operation-reconcile'));
		await waitFor(() =>
			expect(liveState.invalidateAndRefresh).toHaveBeenCalledWith(
				expect.objectContaining({ patterns: ['vms:'], sidebar: true, detailId: 'vm-1' })
			)
		);

		const updated = operationOutcomes.byOperationId('op-reconcile')!;
		expect(updated).toMatchObject({ phase: 'terminal-success', refreshError: null });
		expect(toast.toasts.find((t) => t.key === 'op:op-reconcile')?.type).toBe('success');
		await rerender({ entry: updated });

		await waitFor(() => expect(screen.queryByTestId('operation-refresh-error')).toBeNull());
		expect(screen.queryByTestId('operation-reconcile-error')).toBeNull();
	});
	it('renders reconciliation and stale-refresh guidance without diagnostic redaction', async () => {
		accept('op-not-found');
		operationOutcomes.recordRefreshUnknown(context, 'op-not-found', 'inventory 503');
		vi.mocked(getTask).mockResolvedValue({ detail: undefined } as never);
		render(OperationOutcomeNotice, {
			props: { entry: operationOutcomes.byOperationId('op-not-found')! }
		});

		await fireEvent.click(screen.getByTestId('operation-reconcile'));
		await waitFor(() =>
			expect(screen.getByTestId('operation-reconcile-error').textContent).toBe(
				'Task op-not-found was not found. Inspect task history before retrying.'
			)
		);
		const notice = screen.getByTestId('operation-outcome');
		expect(notice.textContent).not.toContain('[redacted environment dump]');
		expect(screen.getByTestId('operation-guidance').textContent).toContain(
			'Reconcile the operation or retry the state refresh'
		);
		expect(notice.textContent).toContain(
			'Displayed data may be stale, so reconcile before retrying.'
		);
	});

	it('ignores a reconcile that resolves after session clear', async () => {
		accept('op-clear-reconcile');
		operationOutcomes.recordRefreshUnknown(context, 'op-clear-reconcile', 'inventory 503');
		let resolveGet!: (value: unknown) => void;
		vi.mocked(getTask).mockImplementation(
			() => new Promise((resolve) => { resolveGet = resolve; }) as never
		);
		render(OperationOutcomeNotice, {
			props: { entry: operationOutcomes.byOperationId('op-clear-reconcile')! }
		});

		await fireEvent.click(screen.getByTestId('operation-reconcile'));
		await waitFor(() => expect(getTask).toHaveBeenCalled());
		operationOutcomes.clear();
		toast.clear();
		operationOutcomes.recordRefreshUnknown(
			context,
			null,
			'new failure',
			'request:new-reconcile',
			undefined,
			{ patterns: ['vms:'], sidebar: true, detailId: 'vm-1' }
		);
		resolveGet({
			detail: {
				task_id: 'op-clear-reconcile',
				status: 'Succeeded',
				operation: 'CreateVm',
				resource_kind: 'vm',
				resource_id: 'vm-1',
				actor: 'webui',
				started_unix_ms: 1,
				finished_unix_ms: 2
			}
		});
		await Promise.resolve();
		await Promise.resolve();

		expect(operationOutcomes.entries).toHaveLength(1);
		expect(operationOutcomes.byKey('request:new-reconcile')?.refreshError).toBe('new failure');
		expect(operationOutcomes.byOperationId('op-clear-reconcile')).toBeUndefined();
		expect(liveState.invalidateAndRefresh).not.toHaveBeenCalled();
	});

	it('ignores a reconcile rejection after session clear without surfacing a stale error', async () => {
		accept('op-clear-reconcile-error');
		operationOutcomes.recordRefreshUnknown(context, 'op-clear-reconcile-error', 'inventory 503');
		let rejectGet!: (error: unknown) => void;
		vi.mocked(getTask).mockImplementation(
			() => new Promise((_, reject) => { rejectGet = reject; }) as never
		);
		render(OperationOutcomeNotice, {
			props: { entry: operationOutcomes.byOperationId('op-clear-reconcile-error')! }
		});

		await fireEvent.click(screen.getByTestId('operation-reconcile'));
		await waitFor(() => expect(getTask).toHaveBeenCalled());
		operationOutcomes.clear();
		toast.clear();
		rejectGet(new Error('old task api failure'));
		await Promise.resolve();
		await Promise.resolve();

		expect(operationOutcomes.entries).toEqual([]);
		expect(screen.queryByTestId('operation-reconcile-error')).toBeNull();
	});

	it('ignores a notice refresh success completing after session clear', async () => {
		accept('op-clear-refresh');
		operationOutcomes.recordRefreshUnknown(context, 'op-clear-refresh', 'inventory 503');
		let resolveRefresh!: () => void;
		vi.mocked(liveState.invalidateAndRefresh).mockImplementation(
			() => new Promise<void>((resolve) => { resolveRefresh = resolve; })
		);
		render(OperationOutcomeNotice, {
			props: { entry: operationOutcomes.byOperationId('op-clear-refresh')! }
		});

		await fireEvent.click(screen.getByTestId('operation-refresh'));
		await waitFor(() => expect(liveState.invalidateAndRefresh).toHaveBeenCalled());
		operationOutcomes.clear();
		toast.clear();
		operationOutcomes.recordRefreshUnknown(
			context,
			null,
			'new failure',
			'request:new-refresh',
			undefined,
			{ patterns: ['vms:'], sidebar: true, detailId: 'vm-1' }
		);
		resolveRefresh();
		await Promise.resolve();
		await Promise.resolve();

		expect(operationOutcomes.entries).toHaveLength(1);
		expect(operationOutcomes.byKey('request:new-refresh')?.refreshError).toBe('new failure');
	});

	it('ignores a notice refresh failure completing after session clear', async () => {
		accept('op-clear-refresh-error');
		operationOutcomes.recordRefreshUnknown(context, 'op-clear-refresh-error', 'inventory 503');
		let rejectRefresh!: (error: unknown) => void;
		vi.mocked(liveState.invalidateAndRefresh).mockImplementation(
			() => new Promise((_, reject) => { rejectRefresh = reject; }) as never
		);
		render(OperationOutcomeNotice, {
			props: { entry: operationOutcomes.byOperationId('op-clear-refresh-error')! }
		});

		await fireEvent.click(screen.getByTestId('operation-refresh'));
		await waitFor(() => expect(liveState.invalidateAndRefresh).toHaveBeenCalled());
		operationOutcomes.clear();
		toast.clear();
		operationOutcomes.recordRefreshUnknown(
			context,
			null,
			'new failure',
			'request:new-refresh-error',
			undefined,
			{ patterns: ['vms:'], sidebar: true, detailId: 'vm-1' }
		);
		rejectRefresh(new Error('old refresh failed'));
		await Promise.resolve();
		await Promise.resolve();

		expect(operationOutcomes.entries).toHaveLength(1);
		expect(operationOutcomes.byKey('request:new-refresh-error')?.refreshError).toBe('new failure');
		expect(operationOutcomes.byOperationId('op-clear-refresh-error')).toBeUndefined();
	});

});

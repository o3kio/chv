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
});

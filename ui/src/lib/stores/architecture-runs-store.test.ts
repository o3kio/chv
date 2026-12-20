import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({
	PUBLIC_CHV_API_BASE_URL: ''
}));

vi.mock('$app/navigation', () => ({
	goto: vi.fn(),
	refreshAll: vi.fn()
}));

vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'test-token'),
	clearToken: vi.fn()
}));

vi.mock('#lib/bff/architectures.ts', async () => {
	const actual = await vi.importActual<typeof import('#lib/bff/architectures.ts')>(
		'#lib/bff/architectures.ts'
	);
	return {
		...actual,
		apply: vi.fn(),
		destroy: vi.fn(),
		getApplyRun: vi.fn()
	};
});

import { goto } from '$app/navigation';
import {
	apply as bffApply,
	destroy as bffDestroy,
	getApplyRun,
	type ApplyRunDetail,
	type ApplyRunResult
} from '#lib/bff/architectures.ts';
import { liveState } from './live-state.svelte';
import { notifySessionReset } from './session-reset.ts';
import { architectureRunsStore } from './architecture-runs-store.svelte';
import { operationOutcomes } from './operation-outcome.svelte';
import { toast } from './toast.svelte';

const RUN_RESULT: ApplyRunResult = {
	run_id: 'run-1',
	task_id: null,
	status: 'running',
	started_at: null,
	architecture_id: 'arch-1',
	architecture_version_id: 'ver-1',
	plan_id: 'plan-1'
};

function runDetail(id: string, status: ApplyRunDetail['status']): ApplyRunDetail {
	return {
		id,
		architecture_id: 'arch-1',
		architecture_version_id: 'ver-1',
		plan_id: 'plan-1',
		task_id: null,
		status,
		started_at: null,
		finished_at: null,
		requested_by: null,
		result_json: null,
		error_message: null,
		created_at: '2026-10-08T09:00:00Z',
		updated_at: '2026-10-08T09:00:00Z'
	};
}

function deferred<T>() {
	let resolve!: (value: T) => void;
	let reject!: (reason: unknown) => void;
	const promise = new Promise<T>((res, rej) => {
		resolve = res;
		reject = rej;
	});
	return { promise, resolve, reject };
}

describe('architectureRunsStore apply/destroy', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		architectureRunsStore.reset();
		operationOutcomes.clear();
		toast.clear();
		vi.mocked(goto).mockReset();
		vi.mocked(bffApply).mockReset();
		vi.mocked(bffDestroy).mockReset();
		vi.mocked(getApplyRun).mockReset();
	});

	afterEach(() => {
		architectureRunsStore.reset();
	});

	it('refreshes and navigates for an empty-plan run whose task_id is null', async () => {
		const refreshSpy = vi
			.spyOn(liveState, 'invalidateAndRefresh')
			.mockResolvedValue(undefined);
		const infoSpy = vi.spyOn(toast, 'info').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		vi.mocked(bffApply).mockResolvedValue(RUN_RESULT);

		const result = await architectureRunsStore.applyAndNavigate(
			'arch-1',
			'plan-1',
			{ typed_name: 'arch' },
			true
		);

		expect(result).toEqual(RUN_RESULT);
		expect(bffApply).toHaveBeenCalledWith(
			'arch-1',
			'plan-1',
			{ typed_name: 'arch' },
			true,
			'test-token'
		);
		expect(refreshSpy).toHaveBeenCalledWith(
			expect.objectContaining({ patterns: ['architectures:'], detailId: 'arch-1' })
		);
		expect(goto).toHaveBeenCalledWith('/architectures/arch-1/runs/run-1');
		expect(architectureRunsStore.currentRun).toMatchObject({
			id: 'run-1',
			architecture_id: 'arch-1',
			architecture_version_id: 'ver-1',
			plan_id: 'plan-1',
			task_id: null,
			status: 'running'
		});
		expect(operationOutcomes.entries).toHaveLength(0);
		expect(infoSpy).not.toHaveBeenCalled();
		expect(errorSpy).not.toHaveBeenCalled();
	});

	it('drops a late apply result and navigation after a session reset', async () => {
		vi.spyOn(liveState, 'invalidateAndRefresh').mockResolvedValue(undefined);
		let resolveApply!: (value: ApplyRunResult) => void;
		vi.mocked(bffApply).mockReturnValueOnce(
			new Promise((resolve) => (resolveApply = resolve))
		);

		const pending = architectureRunsStore.applyAndNavigate(
			'arch-1',
			'plan-1',
			{ typed_name: 'arch' },
			true
		);
		architectureRunsStore.reset();
		resolveApply(RUN_RESULT);
		await pending;

		expect(architectureRunsStore.currentRun).toBeNull();
		expect(goto).not.toHaveBeenCalled();
	});

	it('destroy runs use the same run-based path without operation-outcome toasts', async () => {
		const refreshSpy = vi
			.spyOn(liveState, 'invalidateAndRefresh')
			.mockResolvedValue(undefined);
		const infoSpy = vi.spyOn(toast, 'info').mockImplementation(() => {});
		const errorSpy = vi.spyOn(toast, 'error').mockImplementation(() => {});
		const destroyResult: ApplyRunResult = {
			...RUN_RESULT,
			run_id: 'run-destroy-1',
			task_id: 'op-destroy-1',
			status: 'queued'
		};
		vi.mocked(bffDestroy).mockResolvedValue(destroyResult);

		const result = await architectureRunsStore.applyAndNavigate(
			'arch-1',
			'plan-destroy-1',
			{ typed_name: 'arch' },
			true,
			'destroy'
		);

		expect(result).toEqual(destroyResult);
		expect(bffDestroy).toHaveBeenCalledWith(
			'arch-1',
			'plan-destroy-1',
			{ typed_name: 'arch' },
			true,
			'test-token'
		);
		expect(refreshSpy).toHaveBeenCalledWith(
			expect.objectContaining({ patterns: ['architectures:'], detailId: 'arch-1' })
		);
		expect(goto).toHaveBeenCalledWith('/architectures/arch-1/runs/run-destroy-1');
		expect(operationOutcomes.entries).toHaveLength(0);
		expect(infoSpy).not.toHaveBeenCalled();
		expect(errorSpy).not.toHaveBeenCalled();
	});
});

describe('architectureRunsStore polling isolation', () => {
	beforeEach(() => {
		vi.useFakeTimers();
		vi.restoreAllMocks();
		architectureRunsStore.reset();
		vi.mocked(getApplyRun).mockReset();
	});

	afterEach(() => {
		architectureRunsStore.reset();
		vi.useRealTimers();
	});

	it('older in-flight tick cannot write, stop, or reschedule after a run-id change', async () => {
		const oldTick = deferred<ApplyRunDetail>();
		const newTick = deferred<ApplyRunDetail>();
		vi.mocked(getApplyRun)
			.mockReturnValueOnce(oldTick.promise)
			.mockReturnValueOnce(newTick.promise);

		architectureRunsStore.pollRun('arch-1', 'run-1', 1000);
		await vi.advanceTimersByTimeAsync(1000);
		expect(getApplyRun).toHaveBeenCalledTimes(1);
		expect(getApplyRun).toHaveBeenLastCalledWith('arch-1', 'run-1', 'test-token');

		architectureRunsStore.pollRun('arch-1', 'run-2', 1000);
		// The old run is terminal, which would stop polling if its late tick
		// were allowed to touch the shared polling state.
		oldTick.resolve(runDetail('run-1', 'succeeded'));
		await vi.advanceTimersByTimeAsync(0);
		expect(architectureRunsStore.currentRun).toBeNull();
		expect(architectureRunsStore.polling).toBe(true);

		await vi.advanceTimersByTimeAsync(1000);
		expect(getApplyRun).toHaveBeenCalledTimes(2);
		expect(getApplyRun).toHaveBeenLastCalledWith('arch-1', 'run-2', 'test-token');
		newTick.resolve(runDetail('run-2', 'running'));
		await vi.advanceTimersByTimeAsync(0);
		expect(architectureRunsStore.currentRun?.id).toBe('run-2');
		expect(architectureRunsStore.currentRun?.status).toBe('running');
		expect(architectureRunsStore.polling).toBe(true);
	});

	it('older tick from a superseded same-run poll cannot overwrite newer state', async () => {
		const oldTick = deferred<ApplyRunDetail>();
		const newTick = deferred<ApplyRunDetail>();
		vi.mocked(getApplyRun)
			.mockReturnValueOnce(oldTick.promise)
			.mockReturnValueOnce(newTick.promise);

		architectureRunsStore.pollRun('arch-1', 'run-1', 1000);
		await vi.advanceTimersByTimeAsync(1000);
		architectureRunsStore.pollRun('arch-1', 'run-1', 1000);
		await vi.advanceTimersByTimeAsync(1000);
		expect(getApplyRun).toHaveBeenCalledTimes(2);

		newTick.resolve(runDetail('run-1', 'running'));
		await vi.advanceTimersByTimeAsync(0);
		expect(architectureRunsStore.currentRun?.status).toBe('running');

		oldTick.resolve(runDetail('run-1', 'failed'));
		await vi.advanceTimersByTimeAsync(0);
		expect(architectureRunsStore.currentRun?.status).toBe('running');
		expect(architectureRunsStore.polling).toBe(true);

		vi.mocked(getApplyRun).mockResolvedValue(runDetail('run-1', 'running'));
		await vi.advanceTimersByTimeAsync(1000);
		expect(getApplyRun).toHaveBeenCalledTimes(3);
	});

	it('stopPolling invalidates an in-flight tick and clears its timer', async () => {
		const pendingTick = deferred<ApplyRunDetail>();
		vi.mocked(getApplyRun).mockReturnValueOnce(pendingTick.promise);

		architectureRunsStore.pollRun('arch-1', 'run-1', 1000);
		await vi.advanceTimersByTimeAsync(1000);
		expect(getApplyRun).toHaveBeenCalledTimes(1);

		architectureRunsStore.stopPolling();
		expect(architectureRunsStore.polling).toBe(false);
		pendingTick.resolve(runDetail('run-1', 'running'));
		await vi.advanceTimersByTimeAsync(0);

		expect(architectureRunsStore.currentRun).toBeNull();
		expect(architectureRunsStore.polling).toBe(false);
		await vi.advanceTimersByTimeAsync(5000);
		expect(getApplyRun).toHaveBeenCalledTimes(1);
	});

	it('keeps polling on a per-action 403 reset and invalidates everything on termination', async () => {
		vi.mocked(getApplyRun).mockResolvedValue(runDetail('run-1', 'running'));
		architectureRunsStore.pollRun('arch-1', 'run-1', 1000);
		await vi.advanceTimersByTimeAsync(1000);
		expect(architectureRunsStore.currentRun?.id).toBe('run-1');
		expect(architectureRunsStore.polling).toBe(true);

		notifySessionReset({ reason: 'auth', sessionTerminated: false });
		expect(architectureRunsStore.currentRun?.id).toBe('run-1');
		expect(architectureRunsStore.polling).toBe(true);
		await vi.advanceTimersByTimeAsync(1000);
		expect(getApplyRun).toHaveBeenCalledTimes(2);

		const pendingTick = deferred<ApplyRunDetail>();
		vi.mocked(getApplyRun).mockReturnValueOnce(pendingTick.promise);
		await vi.advanceTimersByTimeAsync(1000);
		expect(getApplyRun).toHaveBeenCalledTimes(3);

		notifySessionReset({ reason: 'auth', sessionTerminated: true });
		expect(architectureRunsStore.currentRun).toBeNull();
		expect(architectureRunsStore.polling).toBe(false);
		pendingTick.resolve(runDetail('run-1', 'failed'));
		await vi.advanceTimersByTimeAsync(5000);
		expect(architectureRunsStore.currentRun).toBeNull();
		expect(getApplyRun).toHaveBeenCalledTimes(3);
	});
});

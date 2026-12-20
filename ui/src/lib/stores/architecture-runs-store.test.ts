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
		destroy: vi.fn()
	};
});

import { goto } from '$app/navigation';
import {
	apply as bffApply,
	destroy as bffDestroy,
	type ApplyRunResult
} from '#lib/bff/architectures.ts';
import { liveState } from './live-state.svelte';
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

describe('architectureRunsStore apply/destroy', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		architectureRunsStore.reset();
		operationOutcomes.clear();
		toast.clear();
		vi.mocked(goto).mockReset();
		vi.mocked(bffApply).mockReset();
		vi.mocked(bffDestroy).mockReset();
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

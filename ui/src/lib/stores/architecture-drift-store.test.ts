import { beforeEach, describe, expect, it, vi } from 'vitest';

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
		getArchitectureDrift: vi.fn()
	};
});

import {
	getArchitectureDrift,
	type DriftReport
} from '#lib/bff/architectures.ts';
import { liveState } from './live-state.svelte';
import { notifySessionReset } from './session-reset.ts';
import { architectureDriftStore } from './architecture-drift-store.svelte';
import { toast } from './toast.svelte';

const REPORT: DriftReport = {
	drift_report_id: 'drift-1',
	status: 'drifted',
	findings: [
		{
			code: 'DRIFT_MISSING_RESOURCE',
			path: 'instances[0]',
			resource_ref: 'instances/web',
			message: 'instance web missing'
		}
	],
	summary: { total: 1, by_type: { DRIFT_MISSING_RESOURCE: 1 } },
	baseline_version_id: 'ver-1',
	computed_at: '2026-10-08T09:00:00Z',
	cache_hit: false,
	error_message: null
};

describe('architectureDriftStore', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		vi.spyOn(toast, 'success').mockImplementation(() => {});
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		vi.spyOn(liveState, 'invalidateAndRefresh').mockResolvedValue(undefined);
		architectureDriftStore.reset();
	});

	it('stores the report and pins the architecture id', async () => {
		vi.mocked(getArchitectureDrift).mockResolvedValue(REPORT);

		const result = await architectureDriftStore.refresh('arch-1', false);

		expect(result).toEqual(REPORT);
		expect(architectureDriftStore.report).toEqual(REPORT);
		expect(architectureDriftStore.state.lastArchitectureId).toBe('arch-1');
		expect(architectureDriftStore.loading).toBe(false);
	});

	it('drops an in-flight same-id refresh from a reset generation', async () => {
		let resolveOld!: (value: DriftReport) => void;
		let resolveFresh!: (value: DriftReport) => void;
		vi.mocked(getArchitectureDrift)
			.mockReturnValueOnce(new Promise((resolve) => (resolveOld = resolve)))
			.mockReturnValueOnce(new Promise((resolve) => (resolveFresh = resolve)));
		const OLD_REPORT: DriftReport = {
			...REPORT,
			drift_report_id: 'drift-old',
			status: 'no_drift',
			findings: [],
			summary: { total: 0, by_type: {} }
		};

		const oldRefresh = architectureDriftStore.refresh('arch-1', false);
		architectureDriftStore.reset();
		const freshRefresh = architectureDriftStore.refresh('arch-1', false);
		resolveFresh(REPORT);
		await freshRefresh;
		resolveOld(OLD_REPORT);
		await oldRefresh;

		expect(architectureDriftStore.report).toEqual(REPORT);
		expect(architectureDriftStore.error).toBeNull();
	});

	it('drops a late failure from a reset generation', async () => {
		let rejectOld!: (error: unknown) => void;
		vi.mocked(getArchitectureDrift).mockReturnValueOnce(
			new Promise((_resolve, reject) => (rejectOld = reject))
		);

		const oldRefresh = architectureDriftStore.refresh('arch-1', false);
		architectureDriftStore.reset();
		expect(architectureDriftStore.loading).toBe(false);
		rejectOld(new Error('old drift failure'));
		await oldRefresh;

		expect(architectureDriftStore.error).toBeNull();
		expect(architectureDriftStore.loading).toBe(false);
	});

	it('keeps the report on a non-terminating 403 reset and clears on termination', async () => {
		architectureDriftStore.state.report = REPORT;
		architectureDriftStore.state.error = 'transient';
		architectureDriftStore.state.lastArchitectureId = 'arch-1';

		notifySessionReset({ reason: 'auth', sessionTerminated: false });

		expect(architectureDriftStore.report).toEqual(REPORT);
		expect(architectureDriftStore.error).toBe('transient');
		expect(architectureDriftStore.state.lastArchitectureId).toBe('arch-1');

		notifySessionReset({ reason: 'auth', sessionTerminated: true });

		expect(architectureDriftStore.report).toBeNull();
		expect(architectureDriftStore.error).toBeNull();
		expect(architectureDriftStore.state.lastArchitectureId).toBeNull();
	});

	it('clears report, loading, error, and id on reset', async () => {
		architectureDriftStore.state.report = REPORT;
		architectureDriftStore.state.loading = true;
		architectureDriftStore.state.error = 'boom';
		architectureDriftStore.state.lastArchitectureId = 'arch-1';

		architectureDriftStore.reset();

		expect(architectureDriftStore.report).toBeNull();
		expect(architectureDriftStore.loading).toBe(false);
		expect(architectureDriftStore.error).toBeNull();
		expect(architectureDriftStore.state.lastArchitectureId).toBeNull();
	});
});

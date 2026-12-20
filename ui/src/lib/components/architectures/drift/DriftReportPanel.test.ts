import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';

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

import DriftReportPanel from './DriftReportPanel.svelte';
import {
	getArchitectureDrift,
	type DriftReport
} from '#lib/bff/architectures.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';
import { architectureDriftStore } from '#lib/stores/architecture-drift-store.svelte.ts';
import { toast } from '#lib/stores/toast.svelte.ts';

const REPORT_A: DriftReport = {
	drift_report_id: 'drift-a',
	status: 'drifted',
	findings: [
		{
			code: 'DRIFT_MISSING_RESOURCE',
			path: 'instances[0]',
			resource_ref: 'instances/web-a',
			message: 'A finding: instance web-a missing'
		}
	],
	summary: { total: 1, by_type: { DRIFT_MISSING_RESOURCE: 1 } },
	baseline_version_id: 'ver-a',
	computed_at: '2026-10-08T09:00:00Z',
	cache_hit: false,
	error_message: null
};

const REPORT_B: DriftReport = {
	drift_report_id: 'drift-b',
	status: 'no_drift',
	findings: [],
	summary: { total: 0, by_type: {} },
	baseline_version_id: 'ver-b',
	computed_at: '2026-10-08T09:00:00Z',
	cache_hit: false,
	error_message: null
};

describe('DriftReportPanel architecture isolation', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		vi.spyOn(toast, 'success').mockImplementation(() => {});
		vi.spyOn(toast, 'error').mockImplementation(() => {});
		vi.spyOn(liveState, 'invalidateAndRefresh').mockResolvedValue(undefined);
		architectureDriftStore.reset();
	});

	afterEach(() => {
		cleanup();
		architectureDriftStore.reset();
	});

	it('shows B loading then its error branch instead of a cached A report on fresh mount', async () => {
		architectureDriftStore.state.report = REPORT_A;
		architectureDriftStore.state.lastArchitectureId = 'arch-1';

		let rejectB!: (error: unknown) => void;
		vi.mocked(getArchitectureDrift).mockReturnValueOnce(
			new Promise((_resolve, reject) => (rejectB = reject))
		);
		const { getByTestId, getByText, queryByText } = render(DriftReportPanel, {
			props: { architectureId: 'arch-2' }
		});

		await waitFor(() => expect(getByText('Computing drift…')).toBeTruthy());
		await tick();
		expect(queryByText(/A finding: instance web-a missing/)).toBeNull();
		expect(queryByText(/1 finding/)).toBeNull();
		expect(architectureDriftStore.report).toBeNull();

		rejectB(new Error('B drift failed'));
		await waitFor(() => expect(getByTestId('drift-failed-banner')).toBeTruthy());
		const banner = getByTestId('drift-failed-banner');
		expect(banner.textContent).toContain('Could not load drift report.');
		expect(banner.textContent).toContain('B drift failed');
		expect(queryByText(/A finding: instance web-a missing/)).toBeNull();
		expect(queryByText(/1 finding/)).toBeNull();
	});

	it('delays B without flashing A and renders B report once it resolves', async () => {
		architectureDriftStore.state.report = REPORT_A;
		architectureDriftStore.state.lastArchitectureId = 'arch-1';

		let resolveB!: (report: DriftReport) => void;
		vi.mocked(getArchitectureDrift).mockReturnValueOnce(
			new Promise((resolve) => (resolveB = resolve))
		);
		const { getByTestId, getByText, queryByText } = render(DriftReportPanel, {
			props: { architectureId: 'arch-2' }
		});

		await waitFor(() => expect(getByText('Computing drift…')).toBeTruthy());
		expect(queryByText(/A finding: instance web-a missing/)).toBeNull();

		resolveB(REPORT_B);
		await waitFor(() => expect(getByTestId('drift-status-banner')).toBeTruthy());
		expect(getByTestId('drift-status-banner').textContent).toMatch(/no drift detected/i);
		expect(queryByText(/A finding: instance web-a missing/)).toBeNull();
		expect(getArchitectureDrift).toHaveBeenCalledWith(
			'arch-2',
			false,
			'test-token'
		);
	});
});

import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/env/public', () => ({
	PUBLIC_CHV_API_BASE_URL: ''
}));
vi.mock('$app/navigation', () => ({
	refreshAll: vi.fn()
}));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => null),
	clearToken: vi.fn(),
	isLoggedIn: vi.fn(() => true)
}));
vi.mock('#lib/bff/overview.ts', () => ({
	loadOverview: vi.fn()
}));

import { loadOverview } from '#lib/bff/overview.ts';
import { createOverview, toOverviewModel } from '#lib/helpers/dashboard.ts';
import { DashboardStore, dashboard } from './dashboard.svelte.ts';
import { notifySessionReset } from './session-reset.ts';
import { liveState } from './live-state.svelte.ts';

const baseResponse = {
	clusters_total: 1,
	clusters_healthy: 1,
	clusters_degraded: 0,
	nodes_total: 3,
	nodes_degraded: 0,
	vms_running: 2,
	vms_desired_running: 3,
	vms_observed_running: 2,
	vms_observed_known: 2,
	vms_observed_unknown: 1,
	vms_total: 3,
	active_tasks: 0,
	unresolved_alerts: 0,
	maintenance_nodes: 0,
	capacity_hotspots: 0,
	alerts: [],
	recent_tasks: []
};

describe('DashboardStore freshness and retention', () => {
	beforeEach(() => {
		vi.useRealTimers();
		vi.restoreAllMocks();
		vi.mocked(loadOverview).mockReset();
		liveState.clearCache();
		liveState.authExpired = false;
	});

	it('retains the last known overview and marks it stale on repeated failures, then recovers', async () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(1_000_000);
			vi.mocked(loadOverview).mockResolvedValueOnce(baseResponse as any);
			const store = new DashboardStore();
			await store.refresh();
			expect(store.overview.state).toBe('ready');
			expect(store.overview.nodes_total).toBe(3);
			expect(store.lastSuccessAt).toBe(1_000_000);
			expect(store.stale).toBe(false);

			vi.advanceTimersByTime(50_000);
			vi.mocked(loadOverview).mockRejectedValueOnce(new Error('offline'));
			await store.refresh();
			expect(store.overview.state).toBe('ready');
			expect(store.overview.nodes_total).toBe(3);
			expect(store.error).toBe('offline');
			expect(store.lastSuccessAt).toBe(1_000_000);
			expect(store.stale).toBe(true);

			vi.advanceTimersByTime(50_000);
			vi.mocked(loadOverview).mockRejectedValueOnce(new Error('offline again'));
			await store.refresh();
			expect(store.overview.nodes_total).toBe(3);
			expect(store.stale).toBe(true);

			vi.advanceTimersByTime(10_000);
			vi.mocked(loadOverview).mockResolvedValueOnce(baseResponse as any);
			await store.refresh();
			expect(store.stale).toBe(false);
			expect(store.error).toBeNull();
			expect(store.lastSuccessAt).toBe(1_110_000);
		} finally {
			vi.useRealTimers();
		}
	});

	it('shows an error only when the initial overview has no last-known data', async () => {
		vi.mocked(loadOverview).mockRejectedValueOnce(new Error('BFF down'));
		const store = new DashboardStore();
		await store.refresh();
		expect(store.overview.state).toBe('error');
		expect(store.stale).toBe(false);
	});

	it('stops polling on 401 and refuses unauthorized refreshes', async () => {
		vi.useFakeTimers();
		try {
			const authError = Object.assign(new Error('unauthorized'), { status: 401 });
			vi.mocked(loadOverview).mockRejectedValueOnce(authError);
			const store = new DashboardStore();
			store.startPolling(1_000);
			await store.refresh();
			expect(store.authExpired).toBe(true);

			const callsBefore = vi.mocked(loadOverview).mock.calls.length;
			await vi.advanceTimersByTimeAsync(5_000);
			await store.refresh();
			expect(vi.mocked(loadOverview).mock.calls.length).toBe(callsBefore);
		} finally {
			vi.useRealTimers();
		}
	});

	it('revalidates immediately on route return and preserves stale until recovery', async () => {
		vi.mocked(loadOverview).mockResolvedValueOnce(baseResponse as any);
		const store = new DashboardStore();
		await store.refresh();
		expect(store.stale).toBe(false);

		vi.mocked(loadOverview).mockRejectedValueOnce(new Error('offline'));
		await store.refresh();
		expect(store.stale).toBe(true);

		store.setRouteActive(false);
		expect(store.stale).toBe(false);

		// A failure while the dashboard is off-route must not leak a stale banner.
		vi.mocked(loadOverview).mockRejectedValueOnce(new Error('offline again'));
		await store.refresh();
		expect(store.stale).toBe(false);
		expect(store.error).toBe('offline again');

		// Returning revalidates immediately (even though the cache TTL has not
		// elapsed) and keeps the stale marker visible until a refresh succeeds.
		let rejectReturn: (reason: unknown) => void = () => {};
		vi.mocked(loadOverview).mockReturnValueOnce(
			new Promise((_resolve, reject) => {
				rejectReturn = reject;
			}) as any
		);
		const callsBeforeReturn = vi.mocked(loadOverview).mock.calls.length;
		store.setRouteActive(true);
		expect(store.stale).toBe(true);
		expect(vi.mocked(loadOverview).mock.calls.length).toBe(callsBeforeReturn + 1);
		rejectReturn(new Error('still offline'));
		await vi.waitFor(() => expect(store.error).toBe('still offline'));
		expect(store.stale).toBe(true);

		vi.mocked(loadOverview).mockResolvedValueOnce(baseResponse as any);
		await store.refresh();
		expect(store.stale).toBe(false);
		expect(store.error).toBeNull();
	});

	it('ignores a late overview success or failure after another surface expired auth', async () => {
		let resolveLate: (value: unknown) => void = () => {};
		let rejectLate: (reason: unknown) => void = () => {};
		vi.mocked(loadOverview).mockResolvedValueOnce(baseResponse as any);
		const store = new DashboardStore();
		await store.refresh();
		const initialSuccess = store.lastSuccessAt;
		expect(initialSuccess).not.toBeNull();

		vi.mocked(loadOverview).mockReturnValueOnce(
			new Promise((resolve) => {
				resolveLate = resolve;
			}) as any
		);
		const lateSuccess = store.refresh();
		store.markAuthExpired();
		resolveLate({ ...baseResponse, nodes_total: 99 });
		await lateSuccess;
		expect(store.authExpired).toBe(true);
		expect(store.overview.nodes_total).toBe(3);
		expect(store.lastSuccessAt).toBe(initialSuccess);
		expect(store.error).toBeNull();

		store.authExpired = false;
		vi.mocked(loadOverview).mockReturnValueOnce(
			new Promise((_resolve, reject) => {
				rejectLate = reject;
			}) as any
		);
		const lateFailure = store.refresh();
		store.markAuthExpired();
		rejectLate(new Error('offline after expiry'));
		await lateFailure;
		expect(store.authExpired).toBe(true);
		expect(store.error).toBeNull();
		expect(store.stale).toBe(false);
	});

	it('clears the cached overview fallback after a successful dashboard refresh', async () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(2_000_000);
			const fallbackFetcher = vi
				.fn()
				.mockResolvedValueOnce({ ...baseResponse, nodes_total: 7 })
				.mockRejectedValueOnce(new Error('overview offline'));
			await liveState.cachedFetch('overview', fallbackFetcher);
			vi.setSystemTime(2_031_000);
			await expect(liveState.cachedFetch('overview', fallbackFetcher)).resolves.toMatchObject({
				nodes_total: 7
			});
			expect(liveState.cacheStates.overview).toMatchObject({
				fallback: true,
				stale: true,
				failed: true
			});
			expect(liveState.hasCacheFallback).toBe(true);
			expect(liveState.hasStaleData).toBe(true);

			vi.mocked(loadOverview).mockResolvedValueOnce({ ...baseResponse, nodes_total: 8 } as any);
			const store = new DashboardStore();
			vi.setSystemTime(2_040_000);
			await store.refresh();

			expect(store.overview.nodes_total).toBe(8);
			expect(store.stale).toBe(false);
			expect(liveState.cacheStates.overview).toMatchObject({
				fallback: false,
				stale: false,
				failed: false,
				lastError: null,
				lastSuccessAt: 2_040_000
			});
			expect(liveState.hasCacheFallback).toBe(false);
			expect(liveState.hasCacheFailure).toBe(false);
			expect(liveState.hasStaleData).toBe(false);
		} finally {
			vi.useRealTimers();
		}
	});

	it('ignores pending overview settlements after auth expiry and re-login', async () => {
		vi.mocked(loadOverview).mockResolvedValueOnce(baseResponse as any);
		const store = new DashboardStore();
		await store.refresh();
		expect(store.overview.nodes_total).toBe(3);

		// Old-session success that resolves after markAuthExpired +
		// clearAuthExpired must not overwrite the new session's data.
		let resolveOld: (value: unknown) => void = () => {};
		vi.mocked(loadOverview).mockReturnValueOnce(
			new Promise((resolve) => {
				resolveOld = resolve;
			}) as any
		);
		const oldSuccess = store.refresh();
		liveState.markAuthExpired();
		liveState.clearAuthExpired();
		vi.mocked(loadOverview).mockResolvedValueOnce({ ...baseResponse, nodes_total: 5 } as any);
		await store.refresh();
		expect(store.overview.nodes_total).toBe(5);
		const newSuccessAt = store.lastSuccessAt;
		resolveOld({ ...baseResponse, nodes_total: 99 });
		await oldSuccess;
		expect(store.overview.nodes_total).toBe(5);
		expect(store.lastSuccessAt).toBe(newSuccessAt);
		expect(store.error).toBeNull();
		expect(store.authExpired).toBe(false);

		// Old-session failure after re-login must not record error/stale state.
		let rejectOld: (reason: unknown) => void = () => {};
		vi.mocked(loadOverview).mockReturnValueOnce(
			new Promise((_resolve, reject) => {
				rejectOld = reject;
			}) as any
		);
		const oldFailure = store.refresh();
		store.markAuthExpired();
		store.clearAuthExpired();
		rejectOld(new Error('old session offline'));
		await oldFailure;
		expect(store.error).toBeNull();
		expect(store.stale).toBe(false);
		expect(store.overview.nodes_total).toBe(5);
		expect(store.authExpired).toBe(false);

		// Late 401 from the old session must not re-expire the fresh login.
		let rejectOld401: (reason: unknown) => void = () => {};
		vi.mocked(loadOverview).mockReturnValueOnce(
			new Promise((_resolve, reject) => {
				rejectOld401 = reject;
			}) as any
		);
		const old401 = store.refresh();
		store.markAuthExpired();
		store.clearAuthExpired();
		rejectOld401(Object.assign(new Error('unauthorized'), { status: 401 }));
		await old401;
		expect(store.authExpired).toBe(false);
		expect(store.error).toBeNull();
		expect(store.stale).toBe(false);
		expect(store.overview.nodes_total).toBe(5);
	});

	it('coalesces concurrent refreshes into a single overview request', async () => {
		let resolveOverview: (value: unknown) => void = () => {};
		vi.mocked(loadOverview).mockReturnValueOnce(
			new Promise((resolve) => {
				resolveOverview = resolve;
			}) as any
		);
		const store = new DashboardStore();
		const first = store.refresh();
		const second = store.refresh();
		expect(second).toBe(first);
		expect(vi.mocked(loadOverview)).toHaveBeenCalledTimes(1);
		expect(store.isLoading).toBe(true);

		resolveOverview(baseResponse);
		await Promise.all([first, second]);
		expect(vi.mocked(loadOverview)).toHaveBeenCalledTimes(1);
		expect(store.overview.nodes_total).toBe(3);
		expect(store.isLoading).toBe(false);
		expect(store.stale).toBe(false);
	});

	it('avoids a duplicate fetch when the route loader supplied overview metadata', () => {
		const store = new DashboardStore();
		store.applyRouteOverview(toOverviewModel(baseResponse as any), {
			lastSuccessAt: 1_000,
			lastAttemptAt: 1_000,
			stale: false,
			failed: false,
			error: null
		});
		store.setRouteActive(true, { skipRefresh: true });
		expect(vi.mocked(loadOverview)).not.toHaveBeenCalled();
		expect(store.overview.nodes_total).toBe(3);
		expect(store.lastSuccessAt).toBe(1_000);
		expect(store.stale).toBe(false);

		// A route-loader fallback keeps the dashboard stale without a second
		// request, and a fresh loader acquisition clears it.
		store.applyRouteOverview(toOverviewModel(baseResponse as any), {
			lastSuccessAt: 1_000,
			lastAttemptAt: 2_000,
			stale: true,
			failed: true,
			error: 'overview offline'
		});
		expect(store.stale).toBe(true);
		expect(store.error).toBe('overview offline');
		store.applyRouteOverview(toOverviewModel({ ...baseResponse, nodes_total: 8 } as any), {
			lastSuccessAt: 3_000,
			lastAttemptAt: 3_000,
			stale: false,
			failed: false,
			error: null
		});
		expect(vi.mocked(loadOverview)).not.toHaveBeenCalled();
		expect(store.overview.nodes_total).toBe(8);
		expect(store.stale).toBe(false);
		expect(store.error).toBeNull();
	});

	it('does not mark an initial uncached route overview failure stale', () => {
		const store = new DashboardStore();
		store.applyRouteOverview(createOverview('error'), {
			lastSuccessAt: null,
			lastAttemptAt: 1_000,
			stale: true,
			failed: true,
			error: 'overview offline'
		});
		expect(store.overview.state).toBe('error');
		expect(store.error).toBe('overview offline');
		expect(store.lastSuccessAt).toBeNull();
		expect(store.stale).toBe(false);
	});

	it('ignores stale refresh and route-loader settlements after a newer overview success', async () => {
		let rejectOldRefresh: (reason: unknown) => void = () => {};
		vi.mocked(loadOverview).mockReturnValueOnce(
			new Promise((_resolve, reject) => {
				rejectOldRefresh = reject;
			}) as any
		);
		const store = new DashboardStore();
		const inFlight = store.refresh();
		store.applyRouteOverview(toOverviewModel({ ...baseResponse, nodes_total: 9 } as any), {
			lastSuccessAt: 2_000,
			lastAttemptAt: 2_000,
			stale: false,
			failed: false,
			error: null
		});
		rejectOldRefresh(new Error('old refresh offline'));
		await inFlight;
		expect(store.overview.nodes_total).toBe(9);
		expect(store.error).toBeNull();
		expect(store.stale).toBe(false);

		// A newer direct refresh must not be overwritten or marked stale by an
		// older route-loader fallback result.
		vi.mocked(loadOverview).mockResolvedValueOnce({ ...baseResponse, nodes_total: 12 } as any);
		await store.refresh();
		expect(store.overview.nodes_total).toBe(12);
		store.applyRouteOverview(toOverviewModel({ ...baseResponse, nodes_total: 5 } as any), {
			lastSuccessAt: 1_000,
			lastAttemptAt: 1_000,
			stale: true,
			failed: true,
			error: 'old route offline'
		});
		expect(store.overview.nodes_total).toBe(12);
		expect(store.error).toBeNull();
		expect(store.stale).toBe(false);
	});

	it('marks a retained empty overview stale on refresh failure', async () => {
		const emptyResponse = {
			...baseResponse,
			clusters_total: 0,
			clusters_healthy: 0,
			nodes_total: 0,
			vms_running: 0,
			vms_desired_running: 0,
			vms_observed_running: 0,
			vms_observed_known: 0,
			vms_observed_unknown: 0,
			vms_total: 0
		};
		vi.mocked(loadOverview).mockResolvedValueOnce(emptyResponse as any);
		const store = new DashboardStore();
		await store.refresh();
		expect(store.overview.state).toBe('empty');
		expect(store.stale).toBe(false);

		vi.mocked(loadOverview).mockRejectedValueOnce(new Error('offline'));
		await store.refresh();
		expect(store.overview.state).toBe('empty');
		expect(store.stale).toBe(true);
		expect(store.error).toBe('offline');
	});

	it('reset clears retained overview state and ignores old-session settlements', async () => {
		vi.useFakeTimers();
		try {
			vi.setSystemTime(4_000_000);
			vi.mocked(loadOverview).mockResolvedValueOnce({ ...baseResponse, nodes_total: 6 } as any);
			const store = new DashboardStore();
			await store.refresh();
			expect(store.overview.nodes_total).toBe(6);

			// Retain a stale warning and auth/route state before session cleanup.
			vi.mocked(loadOverview).mockRejectedValueOnce(new Error('account offline'));
			await store.refresh();
			expect(store.stale).toBe(true);
			store.setRouteActive(false);
			store.markAuthExpired();
			expect(store.authExpired).toBe(true);
			store.clearAuthExpired();

			let resolveOld: (value: unknown) => void = () => {};
			vi.mocked(loadOverview).mockReturnValueOnce(
				new Promise((resolve) => {
					resolveOld = resolve;
				}) as any
			);
			const oldSuccess = store.refresh();
			expect(store.isLoading).toBe(true);

			store.reset();
			expect(store.overview).toMatchObject({ state: 'loading', nodes_total: 0 });
			expect(store.isLoading).toBe(false);
			expect(store.error).toBeNull();
			expect(store.lastSuccessAt).toBeNull();
			expect(store.lastAttemptAt).toBeNull();
			expect(store.stale).toBe(false);
			expect(store.authExpired).toBe(false);

			// A new-session request can start while the old one is still pending,
			// and the old settlement must not overwrite or clear it.
			let resolveNew: (value: unknown) => void = () => {};
			vi.mocked(loadOverview).mockReturnValueOnce(
				new Promise((resolve) => {
					resolveNew = resolve;
				}) as any
			);
			vi.setSystemTime(4_001_000);
			const newRequest = store.refresh();
			expect(store.isLoading).toBe(true);
			resolveOld({ ...baseResponse, nodes_total: 99 });
			await oldSuccess;
			expect(store.overview).toMatchObject({ state: 'loading', nodes_total: 0 });
			expect(store.lastSuccessAt).toBeNull();
			expect(store.error).toBeNull();
			expect(store.isLoading).toBe(true);

			resolveNew({ ...baseResponse, nodes_total: 2 });
			await newRequest;
			expect(store.overview.nodes_total).toBe(2);
			expect(store.lastSuccessAt).toBe(4_001_000);
			expect(store.stale).toBe(false);
			expect(store.isLoading).toBe(false);

			// A reset route state must not permanently hide stale warnings for
			// the next session.
			vi.mocked(loadOverview).mockRejectedValueOnce(new Error('new session offline'));
			await store.refresh();
			expect(store.stale).toBe(true);

			// An old-session failure settling after reset must be ignored too.
			store.reset();
			let rejectOld: (reason: unknown) => void = () => {};
			vi.mocked(loadOverview).mockReturnValueOnce(
				new Promise((_resolve, reject) => {
					rejectOld = reject;
				}) as any
			);
			const oldFailure = store.refresh();
			store.reset();
			rejectOld(Object.assign(new Error('unauthorized'), { status: 401 }));
			await oldFailure;
			expect(store.overview.state).toBe('loading');
			expect(store.error).toBeNull();
			expect(store.stale).toBe(false);
			expect(store.authExpired).toBe(false);
			expect(store.isLoading).toBe(false);
		} finally {
			vi.useRealTimers();
		}
	});

	it('preserves polling across an ordinary 403 reset but stops it on session termination', async () => {
		vi.useFakeTimers();
		try {
			vi.mocked(loadOverview).mockResolvedValue(baseResponse as any);
			dashboard.startPolling(1_000);
			await vi.advanceTimersByTimeAsync(1_000);
			expect(vi.mocked(loadOverview)).toHaveBeenCalledTimes(1);

			notifySessionReset({ sessionTerminated: false });
			await vi.advanceTimersByTimeAsync(1_000);
			expect(vi.mocked(loadOverview)).toHaveBeenCalledTimes(2);

			notifySessionReset({ sessionTerminated: true });
			await vi.advanceTimersByTimeAsync(5_000);
			expect(vi.mocked(loadOverview)).toHaveBeenCalledTimes(2);
		} finally {
			dashboard.reset();
			vi.useRealTimers();
		}
	});

	it('does not stack polling timers when startPolling is repeated', async () => {
		vi.useFakeTimers();
		try {
			vi.mocked(loadOverview).mockResolvedValue(baseResponse as any);
			const store = new DashboardStore();
			store.startPolling(1_000);
			store.startPolling(1_000);
			await vi.advanceTimersByTimeAsync(1_000);
			expect(vi.mocked(loadOverview)).toHaveBeenCalledTimes(1);
			store.stopPolling();
			await vi.advanceTimersByTimeAsync(5_000);
			expect(vi.mocked(loadOverview)).toHaveBeenCalledTimes(1);
		} finally {
			vi.useRealTimers();
		}
	});
});

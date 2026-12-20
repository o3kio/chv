import { browser } from '$app/env';
import { getStoredToken } from '#lib/api/client.ts';
import { loadOverview } from '#lib/bff/overview.ts';
import {
	createOverview,
	toOverviewModel,
	type OverviewLoadMeta,
	type OverviewModel
} from '#lib/helpers/dashboard.ts';
import { FRESHNESS_POLICY, isAuthExpiryError } from '#lib/webui/freshness.ts';
import { liveState } from './live-state.svelte.ts';
import {
	isSessionTerminatingReset,
	registerSessionResetListener,
	type SessionResetOptions
} from './session-reset.ts';

const POLL_INTERVAL_MS = FRESHNESS_POLICY.poll.dashboardMs;

export class DashboardStore {
	overview = $state<OverviewModel>(createOverview('loading'));
	isLoading = $state(false);
	error = $state<string | null>(null);
	lastSuccessAt = $state<number | null>(null);
	lastAttemptAt = $state<number | null>(null);
	private overviewStale = $state(false);
	authExpired = $state(false);
	/** Bumped on auth-gate transitions so late responses from an old session are ignored. */
	private authEpochValue = 0;
	private refreshSeq = 0;
	/** Invalidates an in-flight direct refresh when a newer route result arrives. */
	private dataGeneration = 0;
	/** Coalesces concurrent dashboard refreshes into one overview request. */
	private refreshPromise: Promise<void> | null = null;
	private refreshPromiseEpochs: { store: number; live: number } | null = null;
	/** Whether the dashboard route is currently mounted. */
	private routeActive = $state(true);
	private intervalId: ReturnType<typeof setInterval> | null = null;
	private pollIntervalMs = POLL_INTERVAL_MS;

	/** Route-scoped stale notice: hidden off-route, retained until recovery. */
	get stale(): boolean {
		return this.routeActive && this.overviewStale;
	}

	set stale(value: boolean) {
		this.overviewStale = value;
	}

	constructor(initial?: OverviewModel) {
		if (initial) {
			this.overview = initial;
		}
	}

	/**
	 * Apply the overview supplied by the route loader together with the cache
	 * acquisition metadata. Older route results must not overwrite a newer
	 * direct refresh, and stale fallbacks keep the route-scoped stale marker.
	 */
	applyRouteOverview(overview: OverviewModel, meta?: OverviewLoadMeta): void {
		const incomingSuccessAt = meta?.lastSuccessAt ?? null;
		if (
			incomingSuccessAt !== null &&
			this.lastSuccessAt !== null &&
			incomingSuccessAt < this.lastSuccessAt
		) {
			return;
		}
		// A newer route result supersedes any older in-flight direct refresh.
		this.dataGeneration += 1;
		this.overview = overview;
		if (meta?.lastAttemptAt !== null && meta?.lastAttemptAt !== undefined) {
			this.lastAttemptAt = meta.lastAttemptAt;
		}
		const hasKnownOverview = overview.state === 'ready' || overview.state === 'empty';
		// Stale classification requires both prior successful acquisition and
		// actual retained overview data. A first-load failure is unavailable,
		// not stale, and must not show the stale banner/chip.
		if (meta?.stale && hasKnownOverview && incomingSuccessAt !== null) {
			this.overviewStale = true;
			this.error = meta.error ?? this.error;
			this.lastSuccessAt = incomingSuccessAt;
			return;
		}
		if (hasKnownOverview) {
			this.overviewStale = false;
			this.error = null;
			if (incomingSuccessAt !== null) this.lastSuccessAt = incomingSuccessAt;
			return;
		}
		this.overviewStale = false;
		this.error = meta?.error ?? this.error;
		if (incomingSuccessAt !== null) this.lastSuccessAt = incomingSuccessAt;
	}

	refresh(): Promise<void> {
		if (!browser || this.authExpired) return Promise.resolve();
		const epochs = { store: this.authEpochValue, live: liveState.authEpoch };
		if (
			this.refreshPromise &&
			this.refreshPromiseEpochs?.store === epochs.store &&
			this.refreshPromiseEpochs.live === epochs.live
		) {
			return this.refreshPromise;
		}
		const promise = this.performRefresh().finally(() => {
			if (this.refreshPromise === promise) {
				this.refreshPromise = null;
				this.refreshPromiseEpochs = null;
			}
		});
		this.refreshPromise = promise;
		this.refreshPromiseEpochs = epochs;
		return promise;
	}

	private async performRefresh(): Promise<void> {
		const authEpoch = this.authEpochValue;
		const liveAuthEpoch = liveState.authEpoch;
		const dataGeneration = this.dataGeneration;
		const seq = ++this.refreshSeq;
		const token = getStoredToken();
		this.isLoading = true;
		this.lastAttemptAt = Date.now();

		try {
			const payload = await loadOverview(token ?? undefined);
			// Ignore a response that settled after another surface established
			// auth expiry, after re-authentication, or after a newer route result.
			if (
				this.authExpired ||
				liveState.authExpired ||
				authEpoch !== this.authEpochValue ||
				liveAuthEpoch !== liveState.authEpoch ||
				dataGeneration !== this.dataGeneration
			) {
				return;
			}
			const now = Date.now();
			this.overview = toOverviewModel(payload);
			this.lastSuccessAt = now;
			this.error = null;
			this.overviewStale = false;
			// Refresh the route-cached overview entry so a fallback created by
			// routes/+page.ts clears once the dashboard itself recovers.
			liveState.recordCacheSuccess('overview', payload, now);
		} catch (err) {
			if (
				this.authExpired ||
				liveState.authExpired ||
				authEpoch !== this.authEpochValue ||
				liveAuthEpoch !== liveState.authEpoch ||
				dataGeneration !== this.dataGeneration
			) {
				return;
			}
			if (isAuthExpiryError(err)) {
				this.markAuthExpired();
				return;
			}
			const message = err instanceof Error ? err.message : 'Failed to load overview';
			this.error = message;
			const hasKnownOverview =
				this.overview.state === 'ready' || this.overview.state === 'empty';
			if (hasKnownOverview) {
				// Retain last-known fleet counts and the stale marker during an
				// outage rather than replacing the overview with an empty model.
				// The marker is hidden off-route by the `stale` getter and kept
				// until a successful refresh clears it. Mirror the cached fallback
				// so global stale indicators stay honest off-route too.
				this.overviewStale = true;
				liveState.recordCacheFallback('overview', message);
			} else {
				this.overview = createOverview('error');
				this.overviewStale = false;
			}
		} finally {
			if (seq === this.refreshSeq) this.isLoading = false;
		}
	}

	/**
	 * Drop all account-scoped dashboard state on session changes. Bump the
	 * generations captured by in-flight requests so their late success/failure
	 * settlements are ignored, and reset auth/route/polling state to a fresh
	 * store default.
	 */
	reset(options?: Pick<SessionResetOptions, 'sessionTerminated'>): void {
		// An ordinary per-action 403 clears account-scoped dashboard data but
		// leaves a mounted dashboard's background polling alive; only a
		// terminating session reset (logout/401/password change) stops it.
		const restartPolling =
			!isSessionTerminatingReset(options) && this.intervalId !== null;
		const pollIntervalMs = this.pollIntervalMs;
		this.authEpochValue += 1;
		this.dataGeneration += 1;
		this.refreshSeq += 1;
		this.stopPolling();
		this.refreshPromise = null;
		this.refreshPromiseEpochs = null;
		this.overview = createOverview('loading');
		this.isLoading = false;
		this.error = null;
		this.lastSuccessAt = null;
		this.lastAttemptAt = null;
		this.overviewStale = false;
		this.authExpired = false;
		this.routeActive = true;
		if (restartPolling) {
			this.startPolling(pollIntervalMs);
		}
	}

	markAuthExpired(): void {
		if (!this.authExpired) this.authEpochValue += 1;
		this.authExpired = true;
		this.refreshPromise = null;
		this.refreshPromiseEpochs = null;
		this.stopPolling();
	}

	clearAuthExpired(): void {
		if (this.authExpired) this.authEpochValue += 1;
		this.authExpired = false;
	}

	/** Clear the route-scoped stale marker explicitly. */
	clearStale(): void {
		this.overviewStale = false;
	}

	/** Scope dashboard stale state to the mounted route and revalidate on enter. */
	setRouteActive(active: boolean, options: { skipRefresh?: boolean } = {}): void {
		this.routeActive = active;
		if (!active || options.skipRefresh) return;
		// Returning to the dashboard without a route-loader acquisition
		// revalidates immediately instead of waiting for the next poll or being
		// suppressed by a still-fresh route cache.
		if (browser && !this.authExpired) {
			void this.refresh();
		}
	}

	startPolling(intervalMs: number = POLL_INTERVAL_MS): void {
		if (this.intervalId) return;
		this.pollIntervalMs = intervalMs;
		this.intervalId = setInterval(() => {
			void this.refresh();
		}, intervalMs);
	}

	stopPolling(): void {
		if (this.intervalId) {
			clearInterval(this.intervalId);
			this.intervalId = null;
		}
	}
}

export const dashboard = new DashboardStore();
registerSessionResetListener((options) => dashboard.reset(options));

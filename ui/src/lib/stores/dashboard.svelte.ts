import { browser } from '$app/env';
import { getStoredToken } from '#lib/api/client.ts';
import { loadOverview } from '#lib/bff/overview.ts';
import { createOverview, toOverviewModel, type OverviewModel } from '#lib/helpers/dashboard.ts';
import { FRESHNESS_POLICY, isAuthExpiryError } from '#lib/webui/freshness.ts';

const POLL_INTERVAL_MS = FRESHNESS_POLICY.poll.dashboardMs;

export class DashboardStore {
	overview = $state<OverviewModel>(createOverview('loading'));
	isLoading = $state(false);
	error = $state<string | null>(null);
	lastSuccessAt = $state<number | null>(null);
	lastAttemptAt = $state<number | null>(null);
	stale = $state(false);
	authExpired = $state(false);
	/** Whether the dashboard route is currently mounted. */
	private routeActive = true;
	private intervalId: ReturnType<typeof setInterval> | null = null;

	constructor(initial?: OverviewModel) {
		if (initial) {
			this.overview = initial;
		}
	}

	async refresh(): Promise<void> {
		if (!browser || this.authExpired) return;

		const token = getStoredToken();
		this.isLoading = true;
		this.lastAttemptAt = Date.now();

		try {
			const payload = await loadOverview(token ?? undefined);
			// Ignore an unauthorized response that settled after another surface
			// already established auth expiry.
			if (this.authExpired) return;
			this.overview = toOverviewModel(payload);
			this.lastSuccessAt = Date.now();
			this.error = null;
			this.stale = false;
		} catch (err) {
			if (isAuthExpiryError(err)) {
				this.authExpired = true;
				this.stopPolling();
				return;
			}
			if (this.authExpired) return;
			this.error = err instanceof Error ? err.message : 'Failed to load overview';
			const hasKnownOverview =
				this.overview.state === 'ready' || this.overview.state === 'empty';
			if (hasKnownOverview) {
				// Retain last-known fleet counts during an outage rather than
				// replacing the overview with an empty/error model.
				this.stale = this.routeActive;
			} else {
				this.overview = createOverview('error');
				this.stale = false;
			}
		} finally {
			this.isLoading = false;
		}
	}

	markAuthExpired(): void {
		this.authExpired = true;
		this.stopPolling();
	}

	clearAuthExpired(): void {
		this.authExpired = false;
	}

	/** Clear the route-scoped stale notice when leaving the dashboard. */
	clearStale(): void {
		this.stale = false;
	}

	/** Scope dashboard stale state to the mounted route. */
	setRouteActive(active: boolean): void {
		this.routeActive = active;
		// A route transition clears the prior route's stale notice so it can
		// neither leak into other pages nor linger on return.
		this.clearStale();
	}

	startPolling(intervalMs: number = POLL_INTERVAL_MS): void {
		if (this.intervalId) return;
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

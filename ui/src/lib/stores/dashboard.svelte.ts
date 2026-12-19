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
	private overviewStale = $state(false);
	authExpired = $state(false);
	/** Whether the dashboard route is currently mounted. */
	private routeActive = $state(true);
	private intervalId: ReturnType<typeof setInterval> | null = null;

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
			this.overviewStale = false;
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
				// Retain last-known fleet counts and the stale marker during an
				// outage rather than replacing the overview with an empty model.
				// The marker is hidden off-route by the `stale` getter and kept
				// until a successful refresh clears it.
				this.overviewStale = true;
			} else {
				this.overview = createOverview('error');
				this.overviewStale = false;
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

	/** Clear the route-scoped stale marker explicitly. */
	clearStale(): void {
		this.overviewStale = false;
	}

	/** Scope dashboard stale state to the mounted route and revalidate on enter. */
	setRouteActive(active: boolean): void {
		this.routeActive = active;
		if (!active) return;
		// Returning to the dashboard revalidates immediately instead of waiting
		// for the next poll or being suppressed by a still-fresh route cache.
		if (browser && !this.authExpired) {
			void this.refresh();
		}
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

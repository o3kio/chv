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
			this.overview = toOverviewModel(payload);
			this.lastSuccessAt = Date.now();
			this.error = null;
			this.stale = false;
		} catch (err) {
			this.error = err instanceof Error ? err.message : 'Failed to load overview';
			const hasKnownOverview =
				this.overview.state === 'ready' || this.overview.state === 'empty';
			if (hasKnownOverview) {
				// Retain last-known fleet counts during an outage rather than
				// replacing the overview with an empty/error model.
				this.stale = true;
			} else {
				this.overview = createOverview('error');
				this.stale = false;
			}
			if (isAuthExpiryError(err)) {
				this.authExpired = true;
				this.stopPolling();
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

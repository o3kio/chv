<script lang="ts">
	import { onMount, onDestroy } from 'svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import { Activity } from 'lucide-svelte';
	import { getMonitoringHealth, type MonitoringHealthResponse } from '#lib/bff/monitoring.ts';
	import { formatAge, formatBytes } from '#lib/monitoring/format.ts';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import {
		FRESHNESS_POLICY,
		classifyFetchFreshness,
		formatAgeSeconds,
		isAuthExpiryError
	} from '#lib/webui/freshness.ts';

	let health = $state<MonitoringHealthResponse | null>(null);
	let failed = $state(false);
	let nowMs = $state(Date.now());
	let lastSuccessAt = $state<number | null>(null);
	let pollInterval: number | null = null;
	let clockInterval: number | null = null;

	const freshness = $derived(
		classifyFetchFreshness({
			lastSuccessAt,
			nowMs,
			failed,
			fallback: failed && health !== null,
			staleAfterMs: FRESHNESS_POLICY.fetch.monitoringHealthStaleAfterMs
		})
	);

	function stopPolling() {
		if (pollInterval !== null) {
			clearInterval(pollInterval);
			pollInterval = null;
		}
	}

	function startPolling() {
		if (pollInterval !== null || liveState.authExpired) return;
		pollInterval = window.setInterval(() => {
			void load();
		}, FRESHNESS_POLICY.poll.monitoringHealthMs);
	}

	async function load() {
		if (liveState.authExpired) {
			stopPolling();
			return;
		}
		const authEpoch = liveState.authEpoch;
		try {
			const response = await getMonitoringHealth();
			// Ignore a response that settled after session expiry or re-login;
			// never apply old-session monitoring state.
			if (liveState.authExpired || authEpoch !== liveState.authEpoch) {
				if (liveState.authExpired) stopPolling();
				return;
			}
			// A response that is not the documented shape (a proxy or
			// misrouted gateway) is a failure — never a guessed state.
			if (!response || typeof response.available !== 'boolean') {
				throw new Error('unexpected response shape');
			}
			health = response;
			failed = false;
			nowMs = Date.now();
			lastSuccessAt = nowMs;
		} catch (err) {
			if (authEpoch !== liveState.authEpoch) {
				if (liveState.authExpired) stopPolling();
				return;
			}
			if (liveState.authExpired) {
				stopPolling();
				return;
			}
			if (isAuthExpiryError(err)) {
				liveState.markAuthExpired();
				stopPolling();
				return;
			}
			// A failed request retains the last known health but marks it stale;
			// it never invents a fresh state.
			failed = true;
			nowMs = Date.now();
		}
	}

	onMount(() => {
		// The age/staleness clock is independent of request completion so a hung
		// request cannot freeze displayed ages or stale classification.
		clockInterval = window.setInterval(() => {
			nowMs = Date.now();
		}, 1000);
		void load();
		if (!liveState.authExpired) startPolling();
	});

	onDestroy(() => {
		stopPolling();
		if (clockInterval !== null) {
			clearInterval(clockInterval);
			clockInterval = null;
		}
	});

	let statusLabel = $derived.by(() => {
		if (failed) return 'unreachable';
		if (!health) return 'loading';
		if (!health.available) return 'degraded';
		if (health.degraded_reason) return 'degraded';
		return 'ok';
	});

	let statusTone = $derived(
		statusLabel === 'ok' ? 'ok' : statusLabel === 'loading' ? 'muted' : 'warn'
	);
</script>

<SectionCard title="Monitoring health" icon={Activity}>
	<div class="monitoring-health">
		<div class="status-row">
			<span class="status-dot {statusTone}"></span>
			<span class="status-label">{statusLabel === 'ok' ? 'Operational' : statusLabel === 'degraded' ? 'Degraded' : statusLabel === 'unreachable' ? 'Unreachable' : 'Loading…'}</span>
		</div>

		{#if freshness.stale}
			<div class="health-row warn" data-testid="monitoring-stale">
				<span role="status">Data may be stale</span>
				<strong>{freshness.ageMs === null ? 'refresh unavailable' : formatAgeSeconds(freshness.ageMs / 1000)}</strong>
			</div>
		{/if}

		{#if health}
			{#if health.available}
				<div class="health-row">
					<span>Last observed</span>
					<strong data-testid="monitoring-last-observed">{health.last_ingest_at_ms ? formatAge(health.last_ingest_at_ms, nowMs) : 'Not reported'}</strong>
				</div>
				{#if health.raw_samples !== undefined}
					<div class="health-row">
						<span>Stored samples</span>
						<strong>{new Intl.NumberFormat().format(health.raw_samples)}</strong>
					</div>
				{/if}
				{#if health.accepted_batches !== undefined}
					<div class="health-row">
						<span>Batches accepted / duplicate</span>
						<strong>{health.accepted_batches} / {health.duplicate_batches ?? 0}</strong>
					</div>
				{/if}
				{#if (health.rejected_batches ?? 0) > 0 || (health.unavailable_batches ?? 0) > 0}
					<div class="health-row warn">
						<span>Rejected / dropped</span>
						<strong>{health.rejected_batches ?? 0} / {health.unavailable_batches ?? 0}</strong>
					</div>
				{/if}
				{#if health.headroom_bytes !== null && health.headroom_bytes !== undefined}
					<div class="health-row">
						<span>Store headroom</span>
						<strong>{formatBytes(health.headroom_bytes)}</strong>
					</div>
				{/if}
				{#if health.headroom_probe_failed}
					<div class="health-row warn">
						<span>Headroom probe</span>
						<strong>failed — floor unverified</strong>
					</div>
				{/if}
			{:else}
				<div class="degraded-note">
					The monitoring history subsystem is unavailable{health.degraded_reason ? `: ${health.degraded_reason}` : '.'}
					This does not indicate a problem with hosts or instances — lifecycle and
					reconciliation are unaffected.
				</div>
			{/if}
		{:else if failed}
			<div class="degraded-note">
				The monitoring health endpoint did not answer. This does not indicate a
				problem with hosts or instances.
			</div>
		{/if}
	</div>
</SectionCard>

<style>
	.monitoring-health {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
	}

	.status-row {
		display: flex;
		align-items: center;
		gap: 0.4rem;
	}

	.status-dot {
		width: 7px;
		height: 7px;
		border-radius: 50%;
	}

	.status-dot.ok {
		background: var(--color-success, #059669);
	}

	.status-dot.warn {
		background: var(--color-warning, #d97706);
	}

	.status-dot.muted {
		background: var(--chv-color-neutral-400, #a3a3a3);
	}

	.status-label {
		font-size: 11px;
		font-weight: 700;
		color: var(--chv-color-neutral-700);
	}

	.health-row {
		display: flex;
		justify-content: space-between;
		font-size: 10px;
		color: var(--chv-color-neutral-600);
		padding: 0.3rem 0.4rem;
		background: var(--bg-surface-muted);
		border-radius: var(--radius-xs);
	}

	.health-row strong {
		font-weight: 700;
		color: var(--chv-color-neutral-900);
	}

	.health-row.warn strong {
		color: var(--color-warning, #d97706);
	}

	.degraded-note {
		font-size: 10px;
		line-height: 1.5;
		color: var(--chv-color-neutral-500);
		padding: 0.4rem;
		background: var(--bg-surface-muted);
		border-radius: var(--radius-xs);
	}
</style>

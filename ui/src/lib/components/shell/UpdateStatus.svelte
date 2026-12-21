<script lang="ts">
	import { onMount } from 'svelte';
	import { AlertTriangle, Loader2, LogIn, RefreshCw, WifiOff } from 'lucide-svelte';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import { taskStream } from '#lib/stores/task-stream.svelte.ts';
	import { dashboard } from '#lib/stores/dashboard.svelte.ts';
	import {
		FRESHNESS_POLICY,
		classifyFetchFreshness,
		formatAgeSeconds,
		summarizeNodeObservations
	} from '#lib/webui/freshness.ts';

	let nowMs = $state(Date.now());
	let refreshing = $state(false);

	onMount(() => {
		const timer = setInterval(() => {
			nowMs = Date.now();
		}, 1000);
		return () => clearInterval(timer);
	});

	const authExpired = $derived(
		liveState.authExpired || taskStream.authExpired || dashboard.authExpired
	);
	const updating = $derived(liveState.isUpdating || dashboard.isLoading || refreshing);
	const liveDegraded = $derived(
		!authExpired &&
			(taskStream.transport === 'polling' ||
				(taskStream.status === 'error' && taskStream.transport !== 'sse'))
	);
	const liveLabel = $derived.by(() => {
		if (authExpired) return 'Live updates unavailable';
		if (liveDegraded) return 'Live updates unavailable/polling';
		if (taskStream.status === 'connecting') return 'Connecting live updates';
		if (taskStream.status === 'open') return 'Live updates connected';
		return 'Live updates idle';
	});

	const fetchFreshness = $derived(
		classifyFetchFreshness({
			lastSuccessAt: liveState.lastSuccessfulFetchAt,
			nowMs,
			failed: liveState.inventoryError !== null || liveState.hasCacheFailure,
			fallback: liveState.hasCacheFallback,
			staleAfterMs: FRESHNESS_POLICY.fetch.staleAfterMs
		})
	);
	const pollState = $derived.by(() => {
		if (taskStream.transport !== 'polling') return 'inactive';
		if (
			taskStream.lastPollSuccessAt !== null &&
			(taskStream.lastPollFailureAt === null ||
				taskStream.lastPollSuccessAt >= taskStream.lastPollFailureAt)
		) {
			return 'succeeded';
		}
		if (taskStream.pollError || taskStream.lastPollFailureAt !== null) return 'failed';
		return 'pending';
	});
	const fleetObservation = $derived(summarizeNodeObservations(liveState.nodes, nowMs));
	const stale = $derived(
		fetchFreshness.stale ||
			liveState.hasStaleData ||
			dashboard.stale ||
			fleetObservation.stale ||
			(authExpired &&
				(liveState.inventoryLoaded || liveState.lastSuccessfulFetchAt !== null))
	);
	const lastFetchLabel = $derived(
		fetchFreshness.ageMs === null
			? 'Never'
			: formatAgeSeconds(fetchFreshness.ageMs / 1000)
	);
	// Announce only semantic state transitions; never controls or ticking ages.
	const liveAnnouncement = $derived.by(() => {
		const parts = [liveLabel];
		if (stale) parts.push('Data may be stale');
		if (updating) parts.push('Updating');
		return parts.join('. ');
	});

	const lastObservedLabel = $derived.by(() => {
		if (fleetObservation.ageSeconds !== null) {
			const age = formatAgeSeconds(fleetObservation.ageSeconds);
			return fleetObservation.stale ? `${age} · stale` : age;
		}
		if (!liveState.inventoryLoaded) return 'Loading';
		if (fleetObservation.unknownCount > 0) return 'Not reported';
		return 'No hosts reported';
	});

	async function handleRefresh() {
		if (refreshing || authExpired) return;
		refreshing = true;
		try {
			await liveState.refreshNow();
		} finally {
			refreshing = false;
			nowMs = Date.now();
		}
	}
</script>

<div class="update-status" data-testid="update-status">
	<div class="sr-only" role="status" aria-live="polite" aria-atomic="true" data-testid="update-live-announcement">
		{liveAnnouncement}
	</div>
	<div class="update-status__row">
		{#if updating}
			<span class="update-chip update-chip--updating" data-testid="update-updating">
				<Loader2 size={12} class="animate-spin" aria-hidden="true" />
				Updating
			</span>
		{/if}
		<span
			class="update-chip"
			class:update-chip--warning={liveDegraded || authExpired}
			class:update-chip--ok={taskStream.status === 'open' && !authExpired}
			data-testid="update-live-status"
			data-transport={taskStream.transport}
			data-poll-state={pollState}
		>
			{#if liveDegraded || authExpired}
				<WifiOff size={12} aria-hidden="true" />
			{/if}
			{liveLabel}
		</span>
		{#if stale}
			<span class="update-chip update-chip--warning" data-testid="update-stale">
				<AlertTriangle size={12} aria-hidden="true" />
				Data may be stale
			</span>
		{/if}
	</div>

	<div class="update-status__row update-status__meta">
		<span data-testid="update-last-observed">Last observed: {lastObservedLabel}</span>
		<span data-testid="update-last-fetch">Last fetch: {lastFetchLabel}</span>
		{#if taskStream.transport === 'polling'}
			<span data-testid="update-poll-state">
				{#if pollState === 'succeeded' && taskStream.lastPollSuccessAt !== null}
					Poll succeeded {formatAgeSeconds(Math.max(0, (nowMs - taskStream.lastPollSuccessAt) / 1000))}
				{:else if pollState === 'failed'}
					Poll failed{taskStream.pollError ? `: ${taskStream.pollError}` : ''}
				{:else}
					Poll pending
				{/if}
			</span>
		{/if}
		{#if authExpired}
			<a class="update-relogin" href="/login" data-testid="relogin-link">
				<LogIn size={12} aria-hidden="true" />
				Sign in again
			</a>
		{:else}
			<button
				type="button"
				class="update-refresh"
				aria-label="Refresh data"
				disabled={updating}
				onclick={handleRefresh}
				data-testid="refresh-data"
			>
				<RefreshCw size={12} class={updating ? 'animate-spin' : ''} aria-hidden="true" />
				Refresh
			</button>
		{/if}
	</div>
</div>

<style>
	.update-status {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
		padding: 0.25rem 0.55rem;
		border: 1px solid var(--content-border);
		border-radius: var(--radius-xs);
		background: var(--content-surface-muted);
		min-width: 0;
	}
	.update-status__row {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: 0.35rem;
		font-size: 11px;
		color: var(--shell-text-secondary);
	}
	.update-status__meta {
		font-size: 10px;
		color: var(--shell-text-muted);
		gap: 0.6rem;
	}
	.update-chip {
		display: inline-flex;
		align-items: center;
		gap: 0.25rem;
		font-weight: 600;
		white-space: nowrap;
	}
	.update-chip--ok {
		color: var(--color-success, #059669);
	}
	.update-chip--warning {
		color: var(--color-warning, #b45309);
	}
	.update-refresh,
	.update-relogin {
		display: inline-flex;
		align-items: center;
		gap: 0.25rem;
		min-height: 24px;
		padding: 0 0.4rem;
		border: 1px solid var(--content-control-border);
		border-radius: var(--radius-xs);
		background: var(--content-surface);
		color: var(--shell-text);
		font-size: 10px;
		font-weight: 600;
		text-decoration: none;
		cursor: pointer;
	}
	.update-refresh:disabled {
		opacity: 0.6;
		cursor: default;
	}
	.update-refresh:focus-visible,
	.update-relogin:focus-visible {
		outline: 2px solid var(--content-focus);
		outline-offset: 2px;
	}
	@media (pointer: coarse) {
		.update-refresh,
		.update-relogin {
			min-height: var(--control-height-comfortable);
			min-width: var(--control-height-comfortable);
		}
	}
</style>

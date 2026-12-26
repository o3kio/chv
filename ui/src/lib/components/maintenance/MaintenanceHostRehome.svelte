<script lang="ts">
	import { onDestroy } from 'svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { getNodeRehome } from '#lib/bff/nodes.ts';
	import {
		buildMaintenanceRehomeView,
		maintenanceEntryBlockReasons,
		type MaintenanceHostView,
		type MaintenanceRehomeLoadState,
		type MaintenanceRehomeView
	} from '#lib/webui/maintenance.ts';
	import MaintenanceRehomePlan from './MaintenanceRehomePlan.svelte';

	interface Props {
		host: MaintenanceHostView;
		/** Incremented by the parent after host actions to reload persisted status. */
		refreshKey?: number;
		onStatus?: (state: MaintenanceRehomeLoadState, view: MaintenanceRehomeView | null) => void;
	}

	let { host, refreshKey = 0, onStatus }: Props = $props();

	let status = $state<MaintenanceRehomeLoadState>('idle');
	let view = $state<MaintenanceRehomeView | null>(null);
	let error = $state('');
	let seq = 0;
	let lastRefreshKey = 0;

	function formatError(err: unknown, fallback: string): string {
		if (!(err instanceof Error)) return fallback;
		const code = 'code' in err && typeof err.code === 'string' ? err.code : '';
		if (code && !err.message.includes(code)) return `${code}: ${err.message}`;
		return err.message || fallback;
	}

	async function load() {
		const current = ++seq;
		status = 'loading';
		error = '';
		onStatus?.('loading', null);
		try {
			const res = await getNodeRehome(host.node_id, getStoredToken() ?? undefined);
			if (current !== seq) return;
			view = buildMaintenanceRehomeView(res);
			status = 'ready';
			onStatus?.('ready', view);
		} catch (err) {
			if (current !== seq) return;
			view = null;
			error = formatError(err, 'Re-home status unavailable');
			status = 'error';
			onStatus?.('error', null);
		}
	}

	$effect(() => {
		const key = refreshKey;
		if (key !== lastRefreshKey) {
			lastRefreshKey = key;
			if (key > 0) void load();
		}
	});

	onDestroy(() => {
		seq += 1;
	});
</script>

<div class="rehome" data-testid={`rehome-status-${host.node_id}`}>
	<div class="rehome-head">
		<span class="rehome-title">Re-home / drain plan status</span>
		<Button
			variant="secondary"
			size="sm"
			disabled={status === 'loading'}
			ariaLabel={`Re-home status for ${host.name || host.node_id}`}
			onclick={load}
		>
			{status === 'loading'
				? 'Loading re-home…'
				: status === 'idle'
					? 'Re-home status'
					: 'Refresh re-home'}
		</Button>
	</div>

	{#if status === 'idle'}
		<p class="rehome-hint">
			Load persisted re-home plan and drain evidence for this host. Status is read-only here; no
			plan cancel, resume, or retry control is exposed.
		</p>
	{:else if status === 'loading'}
		<p class="rehome-hint" role="status">Loading persisted re-home status…</p>
	{:else if status === 'error'}
		<div class="rehome-error" role="alert">
			<span>Re-home status unavailable: {error}</span>
		</div>
	{:else if view}
		<p class="rehome-summary">
			{#if view.summary.unresolvedPlan}
				Unresolved plan {view.summary.unresolvedPlanId ?? 'unknown'} ({view.summary
					.unresolvedPlanState ?? 'unknown'}).
			{:else}
				No unresolved re-home plan.
			{/if}
			Plans returned: {view.plans.length} of {view.summary.planCount}.
		</p>
		{#if view.summary.blocksMaintenanceEntry}
			<p class="rehome-warning" role="status">
				Enter maintenance is blocked for this host by persisted re-home/drain status:
				{maintenanceEntryBlockReasons(view.summary).join(', ')}. Resolve or cancel through a
				supported control-plane surface.
			</p>
		{/if}
		<p class="rehome-counts">
			Blocked entries: {view.summary.blockedEntryCount} · Needs attention: {view.summary
				.needsAttentionEntryCount} · In flight: {view.summary.inFlightEntryCount} · Non-terminal
			migrations: {view.summary.nonTerminalMigrationCount}
		</p>
		{#if view.truncated}
			<p class="rehome-hint" role="status">
				Only {view.plans.length} of {view.summary.planCount} plans are shown (limit {view.limit}).
			</p>
		{/if}
		{#if view.plans.length === 0}
			<p class="rehome-hint">No re-home plans are recorded for this host.</p>
		{/if}
		{#each view.plans as plan (plan.planId)}
			<MaintenanceRehomePlan {plan} />
		{/each}
		<p class="rehome-hint">
			Status reflects persisted control-plane plan/entry rows only; this screen never predicts or
			optimistically applies plan progress.
		</p>
	{/if}
</div>

<style>
	.rehome {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
		width: 100%;
	}

	.rehome-head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
	}

	.rehome-title {
		font-size: 10px;
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--chv-color-neutral-500);
	}

	.rehome-summary,
	.rehome-counts,
	.rehome-hint,
	.rehome-warning {
		margin: 0;
		font-size: 10px;
		line-height: 1.45;
		color: var(--shell-text-secondary);
	}

	.rehome-summary {
		font-weight: 600;
		color: var(--shell-text);
	}

	.rehome-warning {
		padding: 0.35rem 0.5rem;
		border: 1px solid var(--chv-color-warning, #b45309);
		border-radius: 0.25rem;
		color: var(--chv-color-warning, #b45309);
	}

	.rehome-error {
		padding: 0.35rem 0.5rem;
		border: 1px solid var(--chv-color-danger, #b91c1c);
		border-radius: 0.25rem;
		color: var(--chv-color-danger, #b91c1c);
		font-size: 10px;
	}
</style>

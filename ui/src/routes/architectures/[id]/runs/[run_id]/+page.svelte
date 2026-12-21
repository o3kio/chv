<script lang="ts">
	import { goto } from '$app/navigation';
	import { onDestroy } from 'svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import RunStatusBadge from '#lib/components/architectures/runs/RunStatusBadge.svelte';
	import RunOperationsSection from '#lib/components/architectures/runs/RunOperationsSection.svelte';
	import { architectureRunsStore } from '#lib/stores/architecture-runs-store.svelte.ts';
	import { isTerminalRunStatus, type ApplyRunDetail } from '#lib/bff/architectures.ts';
	import type { PageData } from './$types';

	let { data }: { data: PageData } = $props();
	const model = $derived(data.model);

	// Seed the store with the loader's run so the badge paints immediately.
	$effect(() => {
		if (model.state === 'ready') {
			architectureRunsStore.state.currentRun = model.run;
		}
	});

	// Live run is the polled copy from the store (falls back to loader copy).
	const liveRun = $derived<ApplyRunDetail | null>(
		architectureRunsStore.state.currentRun ??
			(model.state === 'ready' ? model.run : null)
	);

	const heading = $derived(
		model.state === 'ready'
			? `Run ${model.run.id.slice(0, 12)}`
			: 'Run'
	);

	// Start polling on mount when the run is non-terminal; stop on destroy.
	$effect(() => {
		if (model.state !== 'ready') return;
		if (isTerminalRunStatus(model.run.status)) return;
		architectureRunsStore.pollRun(model.architecture.id, model.run.id);
	});

	onDestroy(() => {
		architectureRunsStore.stopPolling();
	});

	function fmtTime(iso: string | null): string {
		if (!iso) return '—';
		try {
			return new Date(iso).toLocaleString();
		} catch {
			return iso;
		}
	}

	function fmtDuration(start: string | null, end: string | null): string {
		if (!start) return '—';
		const s = new Date(start).getTime();
		const e = end ? new Date(end).getTime() : Date.now();
		const ms = Math.max(0, e - s);
		const sec = Math.round(ms / 1000);
		if (sec < 60) return `${sec}s`;
		const m = Math.floor(sec / 60);
		const r = sec % 60;
		return `${m}m ${r}s`;
	}

</script>

<svelte:head>
	<title>{heading} · CellHV</title>
</svelte:head>

<div class="page" data-testid="architecture-run-page">
	{#if model.state === 'error'}
		<div class="error-banner" role="alert" data-testid="run-load-error">
			<strong>Could not load run {model.runId}.</strong>
			<span>{model.errorMessage}</span>
			<div>
				<Button
					variant="secondary"
					size="sm"
					onclick={() => goto(`/architectures/${model.architectureId}/runs`)}
				>
					Back to runs
				</Button>
			</div>
		</div>
	{:else if liveRun}
		<header class="page-header">
			<div>
				<button
					type="button"
					class="back-link"
					onclick={() => goto(`/architectures/${model.architecture.id}/runs`)}
					aria-label="Back to runs list"
				>
					← Runs
				</button>
				<h1 class="page-title">Run {liveRun.id}</h1>
				<p class="page-subtitle">
					{model.architecture.display_name ?? model.architecture.name}
				</p>
			</div>
			<div class="header-status">
				<RunStatusBadge status={liveRun.status} />
				{#if architectureRunsStore.state.polling}
					<span class="polling" data-testid="run-polling-indicator" aria-live="polite">
						Polling…
					</span>
				{/if}
			</div>
		</header>

		<section class="facts" aria-label="Run facts" data-testid="run-facts">
			<dl class="dl">
				<div><dt>Started</dt><dd data-testid="run-started-at">{fmtTime(liveRun.started_at ?? liveRun.created_at)}</dd></div>
				<div><dt>Finished</dt><dd data-testid="run-finished-at">{fmtTime(liveRun.finished_at)}</dd></div>
				<div><dt>Duration</dt><dd data-testid="run-duration">{fmtDuration(liveRun.started_at, liveRun.finished_at)}</dd></div>
				<div><dt>Plan</dt><dd data-testid="run-plan-id">{liveRun.plan_id ?? '—'}</dd></div>
				<div><dt>Requested by</dt><dd data-testid="run-requested-by">{liveRun.requested_by ?? '—'}</dd></div>
				<div><dt>Task</dt>
					<dd data-testid="run-task-id">
						{#if liveRun.task_id}
							<a class="link" href={`/tasks/${encodeURIComponent(liveRun.task_id)}`}>{liveRun.task_id}</a>
						{:else}
							—
						{/if}
					</dd>
				</div>
			</dl>
		</section>

		{#if liveRun.status === 'failed' || liveRun.status === 'partially_failed'}
			<div class="banner banner-error" role="alert" data-testid="run-error-banner">
				<strong>
					{liveRun.status === 'failed' ? 'Run failed.' : 'Run partially failed.'}
				</strong>
				{#if liveRun.error_message}
					<span data-testid="run-error-message">{liveRun.error_message}</span>
				{/if}
			</div>
		{:else if liveRun.status === 'succeeded'}
			<div class="banner banner-ok" role="status" data-testid="run-success-banner">
				<strong>All tasks succeeded.</strong>
			</div>
		{:else if liveRun.status === 'cancelled'}
			<div class="banner banner-warn" role="status" data-testid="run-cancelled-banner">
				<strong>Run was cancelled.</strong>
			</div>
		{/if}

		<RunOperationsSection {liveRun} />
	{/if}
</div>

<style>
	.page { display: flex; flex-direction: column; gap: 0.65rem; }
	.page-header {
		display: flex;
		justify-content: space-between;
		align-items: flex-start;
		gap: 0.65rem;
		flex-wrap: wrap;
	}
	.back-link {
		background: none;
		border: none;
		padding: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		cursor: pointer;
		align-self: flex-start;
	}
	.back-link:hover, .back-link:focus-visible {
		color: var(--shell-accent);
		outline: none;
	}
	.page-title {
		font-size: var(--chv-text-2xl);
		font-weight: 600;
		margin: 0;
		font-family: var(--chv-font-mono, monospace);
	}
	.page-subtitle { margin: 0; font-size: var(--chv-text-sm); color: var(--shell-text-secondary); }
	.header-status { display: flex; gap: 0.4rem; align-items: center; }
	.polling {
		font-size: 11px;
		color: var(--shell-text-muted);
		font-style: italic;
	}
	.facts {
		padding: 0.55rem 0.65rem;
		background: var(--shell-surface);
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
	}
	.dl {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(175px, 1fr));
		gap: 0.4rem 0.75rem;
		margin: 0;
	}
	.dl > div { display: flex; flex-direction: column; gap: 0.1rem; }
	.dl dt {
		font-size: 11px;
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--shell-text-muted);
	}
	.dl dd { margin: 0; font-size: var(--chv-text-sm); color: var(--shell-text); }
	.banner {
		display: flex;
		flex-wrap: wrap;
		gap: 0.4rem;
		padding: 0.45rem 0.65rem;
		border-radius: var(--radius-xs);
		font-size: var(--chv-text-sm);
	}
	.banner-error {
		background: var(--status-failed-bg);
		border: 1px solid var(--status-failed-border);
		color: var(--status-failed-text);
	}
	.banner-ok {
		background: var(--status-healthy-bg);
		border: 1px solid var(--status-healthy-border);
		color: var(--status-healthy-text);
	}
	.banner-warn {
		background: var(--status-warning-bg);
		border: 1px solid var(--status-warning-border);
		color: var(--status-warning-text);
	}
	.link {
		color: var(--shell-accent);
		text-decoration: none;
	}
	.link:hover, .link:focus-visible { text-decoration: underline; }
	.error-banner {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		padding: 0.5rem 0.65rem;
		background: var(--status-failed-bg);
		border: 1px solid var(--status-failed-border);
		border-radius: var(--radius-xs);
		color: var(--status-failed-text);
		font-size: var(--chv-text-sm);
	}
</style>

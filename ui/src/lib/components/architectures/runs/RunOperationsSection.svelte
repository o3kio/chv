<script lang="ts">
	import OperationProgressRow from './OperationProgressRow.svelte';
	import type { OperationProgress } from './types.ts';
	import type { ApplyRunDetail } from '#lib/bff/architectures.ts';

	interface Props {
		liveRun: ApplyRunDetail;
	}

	let { liveRun }: Props = $props();

	/**
	 * Best-effort parse of `result_json`. The orchestrator writes a
	 * `{ operations: OperationProgress[] }` payload on terminal transitions;
	 * we tolerate missing/malformed data so a queued run still renders.
	 */
	const operations = $derived.by<OperationProgress[]>(() => {
		if (!liveRun.result_json) return [];
		try {
			const parsed = JSON.parse(liveRun.result_json) as {
				operations?: OperationProgress[];
			};
			return Array.isArray(parsed.operations) ? parsed.operations : [];
		} catch {
			return [];
		}
	});

	const counts = $derived.by(() => {
		const out = { succeeded: 0, failed: 0, cancelled: 0, active: 0 };
		for (const op of operations) {
			if (op.status === 'succeeded') out.succeeded += 1;
			else if (op.status === 'failed') out.failed += 1;
			else if (op.status === 'cancelled') out.cancelled += 1;
			else out.active += 1;
		}
		return out;
	});

	const showFallback = $derived(operations.length === 0 && !!liveRun.task_id);
</script>

<section class="ops-section" aria-label="Task progress" data-testid="run-operations-section">
	<h2 class="ops-title">Tasks</h2>
	{#if operations.length > 0}
		<p class="ops-summary" data-testid="run-operation-summary">
			{operations.length} operations retained: {counts.succeeded} succeeded · {counts.failed} failed
			· {counts.cancelled} cancelled{#if counts.active > 0} · {counts.active} pending/running{/if}.
		</p>
		<ul class="ops-list">
			{#each operations as op, i (op.operation_id ?? i)}
				<OperationProgressRow {op} />
			{/each}
		</ul>
	{:else if showFallback && liveRun.task_id}
		<p class="ops-fallback" data-testid="run-operations-fallback">
			Tasks are tracked individually; open
			<a class="link" href={`/tasks/${encodeURIComponent(liveRun.task_id)}`}>
				task {liveRun.task_id}
			</a>
			for diagnostic detail.
		</p>
	{:else}
		<p class="ops-fallback" data-testid="run-operations-empty">
			No task progress recorded yet.
		</p>
	{/if}
</section>

<style>
	.ops-section { display: flex; flex-direction: column; gap: 0.5rem; }
	.ops-title {
		margin: 0;
		font-size: var(--chv-text-sm);
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--shell-text-secondary);
	}
	.ops-summary {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
	}
	.ops-list {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}
	.ops-fallback {
		margin: 0;
		font-size: var(--chv-text-sm);
		color: var(--shell-text-secondary);
	}
	.link { color: var(--shell-accent); text-decoration: none; }
	.link:hover, .link:focus-visible { text-decoration: underline; }
</style>

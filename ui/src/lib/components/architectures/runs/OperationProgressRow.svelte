<script lang="ts">
	import type { OperationProgress } from './types';

	interface Props {
		op: OperationProgress;
	}

	let { op }: Props = $props();

	const statusLabel: Record<OperationProgress['status'], string> = {
		pending: 'Pending',
		running: 'Running',
		succeeded: 'Succeeded',
		failed: 'Failed',
		cancelled: 'Cancelled'
	};

	const guidance = $derived.by<string | null>(() => {
		if (op.status === 'failed') {
			return 'This operation failed. Keep its actual failed state when retrying; review the task detail before generating a new plan.';
		}
		if (op.status === 'cancelled') {
			return 'Cancelled before completion — this resource was not applied. Other operations keep their recorded outcomes.';
		}
		if (op.status === 'pending') return 'Waiting for earlier operations in the plan.';
		if (op.status === 'running') return 'In progress — follow the linked task for live updates.';
		return null;
	});
</script>

<li class="row" data-testid="operation-progress-row" data-status={op.status}>
	<div class="head">
		<span class="ref" data-testid="operation-progress-ref">{op.resource_ref}</span>
		<span class="action" data-testid="operation-progress-action">{op.action}</span>
		<span
			class="status status-{op.status}"
			data-testid="operation-progress-status"
			aria-label={`Operation status: ${statusLabel[op.status]}`}
		>
			{statusLabel[op.status]}
		</span>
	</div>
	{#if op.status === 'failed' && op.error_message}
		<p class="err" role="alert" data-testid="operation-progress-error">{op.error_message}</p>
	{/if}
	{#if guidance}
		<p class="guide" data-testid="operation-progress-guidance">{guidance}</p>
	{/if}
	{#if op.operation_id}
		<a
			class="link"
			href="/tasks/{encodeURIComponent(op.operation_id)}"
			data-testid="operation-progress-link"
			aria-label={`View task ${op.operation_id}`}
		>
			View task →
		</a>
	{/if}
</li>

<style>
	.row {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
		padding: 0.4rem 0.55rem;
		background: var(--shell-surface);
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
	}
	.head { display: flex; gap: 0.45rem; align-items: center; flex-wrap: wrap; }
	.ref {
		font-family: var(--chv-font-mono, monospace);
		font-size: var(--chv-text-sm);
		color: var(--shell-text);
		font-weight: 600;
	}
	.action {
		text-transform: uppercase;
		letter-spacing: 0.04em;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
	}
	.status {
		display: inline-block;
		padding: 0.08rem 0.35rem;
		border: 1px solid transparent;
		border-radius: var(--radius-xs);
		font-size: var(--chv-text-xs);
		font-weight: 600;
	}
	.status-pending { background: var(--status-warning-bg); border-color: var(--status-warning-border); color: var(--status-warning-text); }
	.status-running { background: var(--status-degraded-bg); border-color: var(--status-degraded-border); color: var(--status-degraded-text); }
	.status-succeeded { background: var(--status-healthy-bg); border-color: var(--status-healthy-border); color: var(--status-healthy-text); }
	.status-failed { background: var(--status-failed-bg); border-color: var(--status-failed-border); color: var(--status-failed-text); }
	.status-cancelled { background: var(--status-unknown-bg); border-color: var(--status-unknown-border); color: var(--status-unknown-text); }
	.err {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--status-failed-text);
	}
	.guide {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
		line-height: 1.4;
	}
	.link {
		font-size: var(--chv-text-xs);
		color: var(--shell-accent);
		text-decoration: none;
	}
	.link:hover, .link:focus-visible { text-decoration: underline; }
</style>

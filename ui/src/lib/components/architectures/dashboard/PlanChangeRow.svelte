<script lang="ts">
	import type { PlanAction, PlanChange, PlanRisk } from '#lib/bff/architectures.ts';
	import type { ReviewedPlanChange } from '#lib/architectures/plan-review.ts';

	interface Props {
		change: PlanChange;
		reviewed?: ReviewedPlanChange;
	}

	let { change, reviewed }: Props = $props();

	const actionLabel: Record<PlanAction, string> = {
		create: 'Create',
		update: 'Update',
		delete: 'Delete',
		replace: 'Replace',
		no_op: 'No-op'
	};

	const riskLabel: Record<PlanRisk, string> = {
		low: 'low',
		medium: 'medium',
		high: 'high',
		destructive: 'destructive'
	};
</script>

<li class="cr" data-testid="plan-change-row" data-risk={change.risk}>
	{#if reviewed}
		<span class="seq" data-testid="plan-change-sequence" aria-label={`Apply step ${reviewed.sequence}`}>
			#{reviewed.sequence}
		</span>
	{/if}
	<span
		class="ac risk-{change.risk}"
		data-testid="plan-change-action"
		aria-label={`${actionLabel[change.action]} (risk: ${riskLabel[change.risk]})`}
	>{actionLabel[change.action]}</span>
	<span class="ref" data-testid="plan-change-ref">{change.resource_ref}</span>
	<span class="dsc" data-testid="plan-change-desc">{change.description}</span>
	<div class="detail-line">
		<span class="risk" data-testid="plan-change-risk">Risk: {riskLabel[change.risk]}</span>
		{#if reviewed}
			<span class="dep" data-testid="plan-change-dependency">{reviewed.dependencyNote}</span>
		{/if}
		{#if change.requires_confirmation || change.risk === 'destructive'}
			<span class="confirm" data-testid="plan-change-confirm">Requires confirmation</span>
		{/if}
	</div>
</li>

<style>
	.cr {
		display: grid;
		grid-template-columns: auto auto minmax(120px, 1fr) minmax(0, 2fr);
		gap: 0.35rem;
		align-items: baseline;
		padding: 0.4rem 0.55rem;
		background: var(--shell-surface-muted);
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		font-size: var(--chv-text-xs);
		color: inherit;
	}
	.seq {
		font-family: var(--chv-font-mono, monospace);
		font-size: 11px;
		font-weight: 700;
		color: var(--shell-text-secondary);
	}
	.detail-line {
		grid-column: 1 / -1;
		display: flex;
		flex-wrap: wrap;
		gap: 0.45rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}
	.confirm {
		font-weight: 700;
		color: var(--status-failed-text);
	}
	.ac {
		display: inline-block;
		padding: 0.1rem 0.45rem;
		font-size: var(--chv-text-xs);
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		border-radius: var(--radius-xs);
		border: 1px solid transparent;
		min-width: 3.25rem;
		text-align: center;
	}
	.risk-low { background: var(--status-healthy-bg); border-color: var(--status-healthy-border); color: var(--status-healthy-text); }
	.risk-medium, .risk-high { background: var(--status-warning-bg); border-color: var(--status-warning-border); color: var(--status-warning-text); }
	.risk-destructive { background: var(--status-failed-bg); border-color: var(--status-failed-border); color: var(--status-failed-text); }
	.ref {
		font-family: var(--chv-font-mono, ui-monospace, SFMono-Regular, monospace);
		color: var(--shell-text);
	}
	.dsc { color: var(--shell-text-secondary); }

	@media (max-width: 720px) { .cr { grid-template-columns: auto auto minmax(0, 1fr); } .dsc { grid-column: 1 / -1; } }
</style>

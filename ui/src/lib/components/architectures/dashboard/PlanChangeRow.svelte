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
		gap: 0.5rem;
		align-items: baseline;
		padding: 0.4rem 0.55rem;
		background: var(--chv-color-neutral-50, #f8fafc);
		border: 1px solid var(--chv-color-neutral-200);
		border-radius: var(--radius-xs);
		font-size: 12px;
		color: inherit;
	}
	.seq {
		font-family: var(--chv-font-mono, monospace);
		font-size: 11px;
		font-weight: 700;
		color: var(--chv-color-neutral-600);
	}
	.detail-line {
		grid-column: 1 / -1;
		display: flex;
		flex-wrap: wrap;
		gap: 0.6rem;
		font-size: 11px;
		color: var(--chv-color-neutral-500);
	}
	.confirm {
		font-weight: 700;
		color: rgb(153, 27, 27);
	}
	.ac {
		display: inline-block;
		padding: 0.1rem 0.45rem;
		font-size: 11px;
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		border-radius: var(--radius-xs);
		color: white;
		min-width: 60px;
		text-align: center;
	}
	.risk-low { background: #15803d; }
	.risk-medium { background: #b45309; }
	.risk-high { background: #c2410c; }
	.risk-destructive { background: #b91c1c; }
	.ref {
		font-family: var(--chv-font-mono, ui-monospace, SFMono-Regular, monospace);
		color: var(--chv-color-neutral-700);
	}
	.dsc { color: var(--chv-color-neutral-600); }
</style>

<script lang="ts">
	import { buildOverviewMetrics, type OverviewModel } from '#lib/helpers/dashboard.ts';

	interface Props {
		overview: OverviewModel;
	}

	let { overview }: Props = $props();

	const metrics = $derived(buildOverviewMetrics(overview));
</script>

<div class="cockpit-metrics" aria-label="Global fleet overview metrics">
	{#each metrics as metric (metric.id)}
		<article class="overview-metric" data-scope={metric.scope} data-testid={`overview-metric-${metric.id}`}>
			<div class="overview-metric__top">
				<span class="overview-metric__label">{metric.label}</span>
				<span class="overview-metric__scope">{metric.scope}</span>
			</div>
			<div class="overview-metric__value-row">
				<span class="overview-metric__value" style:color={metric.color === 'neutral' ? 'var(--shell-text-muted)' : `var(--color-${metric.color})`}>
					{metric.value}
				</span>
				{#if metric.unit}
					<span class="overview-metric__unit">{metric.unit}</span>
				{/if}
			</div>
			<p class="overview-metric__note">{metric.note}</p>
		</article>
	{/each}
</div>

<style>
	.cockpit-metrics {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(170px, 1fr));
		gap: 0.75rem;
	}

	.overview-metric {
		min-width: 0;
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		padding: 0.55rem 0.75rem;
		background: var(--content-surface);
		border: 1px solid var(--content-border);
		border-radius: var(--radius-xs);
	}

	.overview-metric__top {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 0.4rem;
		flex-wrap: wrap;
	}

	.overview-metric__label {
		font-size: 10px;
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.05em;
		color: var(--content-muted);
	}

	.overview-metric__scope {
		font-size: 9px;
		font-weight: 600;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--shell-text-muted);
	}

	.overview-metric__value-row {
		display: flex;
		align-items: baseline;
		gap: 0.3rem;
		flex-wrap: wrap;
	}

	.overview-metric__value {
		font-size: var(--chv-text-lg);
		font-weight: 700;
		line-height: 1;
	}

	.overview-metric__unit {
		font-size: 10px;
		font-weight: 500;
		color: var(--content-subtle);
	}

	.overview-metric__note {
		margin: 0;
		font-size: 10px;
		line-height: 1.4;
		color: var(--shell-text-secondary);
	}
</style>

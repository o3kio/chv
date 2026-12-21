<script lang="ts">
	import { CircleHelp } from 'lucide-svelte';
	import Tooltip from '#lib/components/shared/Tooltip.svelte';
	import { buildOverviewMetrics, type OverviewModel } from '#lib/helpers/dashboard.ts';

	interface Props { overview: OverviewModel; }
	let { overview }: Props = $props();
	const metrics = $derived(buildOverviewMetrics(overview));
</script>

<div class="cockpit-metrics" role="list" aria-label="Global fleet overview metrics">
	{#each metrics as metric (metric.id)}
		<article class="overview-metric" role="listitem" data-scope={metric.scope} data-testid={`overview-metric-${metric.id}`}>
			<div class="overview-metric__label">
				<span>{metric.label}</span>
				<Tooltip content={`${metric.scope}. ${metric.note}. Source: overview API.`}>
					{#snippet children(id)}
						<button type="button" class="overview-metric__help" aria-label={`About ${metric.label}`} aria-describedby={id}>
							<CircleHelp size={13} aria-hidden="true" />
						</button>
					{/snippet}
				</Tooltip>
			</div>
			<div class="overview-metric__value-row">
				<span class="overview-metric__value" style:color={metric.color === 'neutral' ? 'var(--shell-text-muted)' : `var(--color-${metric.color})`}>{metric.value}</span>
				{#if metric.unit}<span class="overview-metric__unit">{metric.unit}</span>{/if}
			</div>
		</article>
	{/each}
</div>

<style>
	.cockpit-metrics { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); border: 1px solid var(--shell-line); border-radius: var(--radius-xs); background: var(--shell-surface); }
	.overview-metric { display: grid; min-width: 0; grid-template-columns: minmax(0, 1fr) auto; align-items: center; gap: 0.25rem 0.5rem; padding: 0.45rem 0.65rem; }
	.overview-metric + .overview-metric { border-left: 1px solid var(--shell-line); }
	.overview-metric__label { display: flex; min-width: 0; align-items: center; gap: 0.25rem; color: var(--shell-text-secondary); font-size: var(--chv-text-xs); line-height: 1.25; }
	.overview-metric__help { display: inline-flex; min-width: 1.5rem; min-height: 1.5rem; flex: none; align-items: center; justify-content: center; border: 0; border-radius: var(--radius-xs); background: transparent; color: var(--shell-text-muted); cursor: help; }
	.overview-metric__help:hover { color: var(--shell-text); background: var(--content-hover); }
	.overview-metric__help:focus-visible { outline: 2px solid var(--content-focus); outline-offset: 1px; }
	.overview-metric__value-row { display: flex; min-width: 0; grid-column: 1 / -1; align-items: baseline; gap: 0.35rem; }
	.overview-metric__value { font-size: var(--chv-text-lg); font-variant-numeric: tabular-nums; font-weight: 650; line-height: 1.1; }
	.overview-metric__unit { overflow: hidden; color: var(--shell-text-muted); font-size: var(--chv-text-xs); text-overflow: ellipsis; white-space: nowrap; }
	@media (max-width: 1000px) { .cockpit-metrics { grid-template-columns: repeat(2, minmax(0, 1fr)); } .overview-metric:nth-child(odd) { border-left: 0; } .overview-metric:nth-child(n + 3) { border-top: 1px solid var(--shell-line); } }
	@media (max-width: 520px) { .cockpit-metrics { grid-template-columns: 1fr; } .overview-metric + .overview-metric { border-top: 1px solid var(--shell-line); border-left: 0; } }
	@media (pointer: coarse) { .overview-metric__help { min-width: var(--control-height-comfortable, 2.5rem); min-height: var(--control-height-comfortable, 2.5rem); } }
</style>

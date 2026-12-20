<script lang="ts">
	import type { CapacityOverview } from '#lib/helpers/dashboard.ts';

	interface Props {
		capacity: CapacityOverview;
	}

	let { capacity }: Props = $props();

	const scopeLabel = $derived(
		`Global fleet allocation · ${capacity.reportingHosts} of ${capacity.totalHosts} host${capacity.totalHosts === 1 ? '' : 's'} reporting capacity`
	);
</script>

<div class="capacity-panel" data-testid="capacity-panel">
	<p class="capacity-scope">{scopeLabel}</p>
	<div class="capacity-grid">
		{#each capacity.cards as card (card.id)}
			<article
				class="capacity-card"
				class:capacity-card--warning={card.level === 'warning'}
				class:capacity-card--critical={card.level === 'critical'}
				data-level={card.level}
				data-testid={`capacity-card-${card.id}`}
			>
				<div class="capacity-card__header">
					<h4>{card.label}</h4>
					<span class="capacity-ratio">{card.ratioLabel}</span>
				</div>
				<p class="capacity-value">{card.value}</p>
				<p class="capacity-unit">{card.unit}</p>
				<p class="capacity-detail">{card.detail}</p>
				<p class="capacity-meta">
					{card.sampleAgeLabel} · Source: {card.source}
				</p>
			</article>
		{/each}
	</div>
	{#if capacity.missingHosts > 0}
		<p class="capacity-missing" role="note">
			Missing telemetry: {capacity.missingHosts} host{capacity.missingHosts === 1 ? '' : 's'} did not supply placement capacity for one or more resources.
		</p>
	{/if}
	<p class="capacity-utilization">
		Allocation is committed placement against reported host capacity; live CPU and memory utilization telemetry is not reported and is not inferred.
	</p>
</div>

<style>
	.capacity-panel {
		display: flex;
		flex-direction: column;
		gap: 0.55rem;
		min-width: 0;
	}

	.capacity-scope,
	.capacity-missing,
	.capacity-utilization {
		margin: 0;
		font-size: var(--chv-text-xs);
		line-height: 1.45;
		color: var(--shell-text-muted);
	}

	.capacity-missing {
		color: var(--color-warning);
		font-weight: 600;
	}

	.capacity-grid {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
		gap: 0.55rem;
	}

	.capacity-card {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
		min-width: 0;
		padding: 0.6rem 0.7rem;
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-sm);
		background: var(--shell-surface-muted);
	}

	.capacity-card--warning {
		border-color: var(--color-warning);
	}

	.capacity-card--critical {
		border-color: var(--color-danger);
	}

	.capacity-card__header {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 0.4rem;
		flex-wrap: wrap;
	}

	.capacity-card h4 {
		margin: 0;
		font-size: 10px;
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.05em;
		color: var(--shell-text-muted);
	}

	.capacity-ratio {
		font-size: 10px;
		font-weight: 700;
		color: var(--shell-text-secondary);
	}

	.capacity-card--warning .capacity-ratio,
	.capacity-card--critical .capacity-ratio {
		color: var(--color-warning);
	}

	.capacity-card--critical .capacity-ratio {
		color: var(--color-danger);
	}

	.capacity-value {
		margin: 0.1rem 0 0;
		font-size: var(--chv-text-lg);
		font-weight: 700;
		line-height: 1.15;
		color: var(--shell-text);
		overflow-wrap: anywhere;
	}

	.capacity-unit,
	.capacity-detail,
	.capacity-meta {
		margin: 0;
		font-size: 10px;
		line-height: 1.4;
		color: var(--shell-text-secondary);
		overflow-wrap: anywhere;
	}

	.capacity-meta {
		color: var(--shell-text-muted);
	}
</style>

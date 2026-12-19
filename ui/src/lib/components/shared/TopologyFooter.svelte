<script lang="ts">
	import { AlertTriangle } from 'lucide-svelte';

	interface Props {
		error?: string | null;
	}

	let { error = null }: Props = $props();
</script>

<div class="canvas-footer">
	{#if error}
		<div class="canvas-error" role="alert" data-testid="topology-inventory-error">
			<AlertTriangle size={12} aria-hidden="true" />
			<span>Fleet inventory unavailable: {error}. Showing last known resources when available.</span>
		</div>
	{/if}
	<div class="legend">
		<div class="legend-item"><div class="dot dc"></div> Datacenter</div>
		<div class="legend-item"><div class="dot node"></div> Host</div>
		<div class="legend-item"><div class="dot vm"></div> Instance</div>
	</div>
</div>

<style>
	.canvas-footer {
		padding: 0.5rem 0.75rem;
		border-top: 1px solid var(--content-border);
		background: var(--content-surface-muted);
	}

	.canvas-error {
		display: flex;
		align-items: center;
		gap: 0.35rem;
		margin-bottom: 0.4rem;
		font-size: 10px;
		color: var(--color-danger);
	}

	.legend {
		display: flex;
		gap: 1rem;
	}

	.legend-item {
		display: flex;
		align-items: center;
		gap: 0.35rem;
		font-size: 10px;
		color: var(--content-muted);
	}

	.dot {
		width: 6px;
		height: 6px;
		border-radius: 50%;
	}

	.dot.dc { background: var(--chart-series-secondary); }
	.dot.node { background: var(--chart-series-primary); }
	.dot.vm { background: var(--chart-series-warning); }
</style>

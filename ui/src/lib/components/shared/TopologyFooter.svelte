<div class="canvas-footer">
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

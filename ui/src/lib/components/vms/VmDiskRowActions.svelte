<script lang="ts">
	interface Props {
		row: Record<string, any>;
		resizeReasonId: string;
		onlineResizeReasonId: string;
		onResize: () => void;
		onOnlineResize: () => void;
		onDetach: () => void;
	}

	let {
		row,
		resizeReasonId,
		onlineResizeReasonId,
		onResize,
		onOnlineResize,
		onDetach
	}: Props = $props();
</script>

<div class="row-actions">
	<button
		type="button"
		class="inline-action"
		aria-disabled={row.resize.enabled ? undefined : 'true'}
		aria-describedby={row.resize.enabled ? undefined : resizeReasonId}
		title={row.resize.enabled ? 'Grow this attached disk' : row.resize.reason}
		onclick={() => {
			if (row.resize.enabled) onResize();
		}}
		data-testid={`disk-resize-${row.volume_id}`}
	>
		Resize
	</button>
	{#if row.onlineVisible}
		<button
			type="button"
			class="inline-action"
			aria-disabled={row.onlineResize.enabled ? undefined : 'true'}
			aria-describedby={row.onlineResize.enabled ? undefined : onlineResizeReasonId}
			title={
				row.onlineResize.enabled
					? 'Grow this disk while the instance is running'
					: row.onlineResize.reason
			}
			onclick={() => {
				if (row.onlineResize.enabled) onOnlineResize();
			}}
			data-testid={`disk-online-resize-${row.volume_id}`}
		>
			Resize online
		</button>
	{/if}
	<a
		class="cell-link"
		href={`/volumes/${row.volume_id}`}
		aria-label={`Volume page for ${row.name}`}
	>
		Volume page
	</a>
	<button
		type="button"
		class="inline-action"
		onclick={onDetach}
		data-testid={`disk-detach-${row.volume_id}`}
	>
		Detach
	</button>
</div>

<style>
	.cell-link {
		color: var(--shell-text);
		font-weight: 600;
		text-decoration: none;
	}

	.cell-link:hover {
		color: var(--shell-accent);
		text-decoration: underline;
	}

	.row-actions {
		display: inline-flex;
		align-items: center;
		justify-content: flex-end;
		gap: 0.5rem;
	}

	.inline-action {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		height: 1.75rem;
		padding: 0 0.5rem;
		font-size: var(--chv-text-xs);
		font-weight: 500;
		color: var(--action-secondary-text);
		background: var(--action-secondary-bg);
		border: 1px solid var(--action-secondary-border);
		border-radius: var(--radius-xs);
		cursor: pointer;
	}

	.inline-action:hover {
		background: var(--action-secondary-bg-hover);
		border-color: var(--action-secondary-border-hover);
	}

	.inline-action:focus-visible {
		outline: 2px solid var(--content-focus);
		outline-offset: 2px;
	}

	.inline-action[aria-disabled='true'] {
		color: var(--content-disabled-text);
		background: var(--content-disabled-bg);
		border-color: var(--content-border);
		cursor: not-allowed;
	}

	.inline-action[aria-disabled='true']:hover {
		background: var(--content-disabled-bg);
		border-color: var(--content-border);
	}

	@media (pointer: coarse) {
		.inline-action {
			min-height: 2.5rem;
			min-width: 2.5rem;
		}
	}

	@media (prefers-reduced-motion: reduce) {
		.inline-action {
			transition: none;
		}
	}
</style>

<script lang="ts">
	interface Props {
		notice: string | null;
	}

	let { notice }: Props = $props();
</script>

{#if notice}
	<div class="refresh-notice" role="status" aria-live="polite" data-testid="vm-detail-refresh-notice">
		{notice}
	</div>
{/if}

<style>
	.refresh-notice {
		padding: 0.35rem 0.65rem;
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		background: var(--content-surface-muted);
		color: var(--shell-text-secondary);
		font-size: var(--chv-text-xs);
	}
</style>

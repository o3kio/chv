<script lang="ts">
	import { LayoutGrid } from 'lucide-svelte';

	let { ctaHref = '/architectures/new' }: { ctaHref?: string } = $props();
</script>

<div
	class="empty-state"
	role="status"
	aria-live="polite"
	data-testid="architectures-empty-state"
>
	<div class="empty-state-icon" aria-hidden="true">
		<LayoutGrid size={48} />
	</div>
	<h2 class="empty-state-title">No architectures yet</h2>
	<p class="empty-state-description" data-testid="empty-guidance">
		Start from a real starter topology, import YAML, or design your first draft on the
		canvas with the inspector. Architectures stay as drafts until you Validate, run a
		Fleet check, generate a Plan, Review, confirm Apply, and Observe drift.
	</p>
	<div class="empty-state-actions">
		<a class="empty-state-cta" href={ctaHref}>
			Create your first architecture
		</a>
	</div>
</div>

<style>
	.empty-state {
		display: flex;
		flex-direction: column;
		align-items: center;
		justify-content: center;
		padding: 3rem 1.5rem;
		text-align: center;
	}

	.empty-state-icon {
		color: var(--content-subtle);
		margin-bottom: 1rem;
	}

	.empty-state-title {
		font-size: var(--chv-text-lg);
		font-weight: 600;
		color: var(--content-text);
		margin: 0 0 0.5rem 0;
	}

	.empty-state-description {
		font-size: var(--chv-text-sm);
		color: var(--content-muted);
		max-width: 480px;
		margin: 0 0 1.5rem 0;
		line-height: 1.5;
	}

	.empty-state-actions {
		display: flex;
		gap: 0.75rem;
		flex-wrap: wrap;
		justify-content: center;
	}

	.empty-state-cta {
		display: inline-flex;
		min-height: var(--control-height-compact, 2rem);
		align-items: center;
		justify-content: center;
		padding: 0.25rem 0.75rem;
		border: 1px solid transparent;
		border-radius: var(--radius-xs);
		background: var(--action-primary-bg);
		color: var(--action-primary-text);
		font-size: var(--chv-text-xs);
		font-weight: 600;
		text-decoration: none;
	}

	.empty-state-cta:hover { background: var(--action-primary-bg-hover); }
	.empty-state-cta:focus-visible { outline: 2px solid var(--content-focus); outline-offset: 2px; }
	@media (pointer: coarse) { .empty-state-cta { min-height: var(--control-height-comfortable, 2.5rem); } }
</style>

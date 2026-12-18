<script lang="ts">
	import { AlertTriangle, Loader2 } from 'lucide-svelte';
	import type { NavTreeEmptyKind } from '#lib/shell/nav-infrastructure-tree.ts';

	interface Props {
		emptyKind: NavTreeEmptyKind;
		error: string | null;
		normalizedQuery: string;
		onRetry: () => void;
	}

	let { emptyKind, error, normalizedQuery, onRetry }: Props = $props();
</script>

{#if emptyKind === 'loading'}
	<div
		class="py-2 px-4 text-[10px] text-(--sidebar-text-muted) flex items-center gap-2"
		data-testid="nav-loading"
		role="status"
	>
		<Loader2 size={12} class="animate-spin" aria-hidden="true" />
		<span>Syncing fleet...</span>
	</div>
{:else if emptyKind === 'error'}
	<div class="app-nav__state app-nav__state--error" role="alert" data-testid="nav-inventory-error">
		<div class="flex items-center gap-1.5 font-medium">
			<AlertTriangle size={12} aria-hidden="true" />
			<span>Unable to load fleet inventory.</span>
		</div>
		{#if error}
			<span class="app-nav__state-detail">{error}</span>
		{/if}
		<button type="button" class="app-nav__retry" onclick={onRetry}>Retry</button>
	</div>
{:else}
	{#if error}
		<div class="app-nav__state app-nav__state--error" role="alert" data-testid="nav-refresh-error">
			<div class="flex items-center gap-1.5 font-medium">
				<AlertTriangle size={12} aria-hidden="true" />
				<span>Inventory refresh failed. Showing last loaded inventory.</span>
			</div>
			<span class="app-nav__state-detail">{error}</span>
			<button type="button" class="app-nav__retry" onclick={onRetry}>Retry</button>
		</div>
	{/if}

	{#if emptyKind === 'search-empty'}
		<div
			class="py-2 px-4 text-[10px] text-(--sidebar-text-muted)"
			data-testid="nav-search-empty"
			role="status"
		>
			No resources match "{normalizedQuery}".
		</div>
	{:else if emptyKind === 'inventory-empty'}
		<div
			class="py-2 px-4 text-[10px] text-(--sidebar-text-muted)"
			data-testid="nav-empty"
			role="status"
		>
			No hosts enrolled.
		</div>
	{/if}
{/if}

<style>
	.app-nav__state {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		margin: 0.125rem 0.25rem 0.25rem 0;
		padding: 0.4rem 0.5rem;
		border-radius: var(--radius-xs);
		font-size: 10px;
		line-height: 1.35;
	}

	.app-nav__state--error {
		border: 1px solid color-mix(in srgb, var(--color-danger) 45%, transparent);
		background: color-mix(in srgb, var(--color-danger) 10%, transparent);
		color: var(--sidebar-text-strong);
	}

	.app-nav__state-detail {
		color: var(--sidebar-text);
		overflow-wrap: anywhere;
	}

	.app-nav__retry {
		align-self: flex-start;
		padding: 0.15rem 0.4rem;
		border: 1px solid var(--sidebar-border);
		border-radius: var(--radius-xs);
		background: transparent;
		color: inherit;
		cursor: pointer;
		font-size: 10px;
	}

	.app-nav__retry:hover {
		background: var(--sidebar-hover);
	}

	.app-nav__retry:focus-visible {
		outline: 2px solid var(--color-primary);
		outline-offset: 1px;
	}
</style>

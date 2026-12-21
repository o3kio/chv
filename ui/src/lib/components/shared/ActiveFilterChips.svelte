<script lang="ts">
	import { X } from 'lucide-svelte';
	import { slide } from 'svelte/transition';
	import { booleanFilterValue, isFilterValueActive, type FilterOption } from './filter-types.ts';

	interface Props {
		filters: FilterOption[];
		activeFilters: Record<string, unknown>;
		primaryFilterKey?: string;
		onFilterChange: (key: string, value: unknown) => void;
		onClearAll: () => void;
	}

	let { filters, activeFilters, primaryFilterKey, onFilterChange, onClearAll }: Props = $props();
	const entries = $derived(
		Object.entries(activeFilters).filter(
			([key, value]) =>
				key !== primaryFilterKey &&
				isFilterValueActive(filters.find((filter) => filter.key === key), value)
		)
	);
	// The primary search input is always visible in the toolbar, so chips and
	// Clear all are rendered only when at least one other filter is active.
	const hasAnyActive = $derived(entries.length > 0);

	function displayValue(key: string, value: unknown) {
		const filter = filters.find((item) => item.key === key);
		if (filter?.type === 'select') return filter.options?.find((option) => option.value === value)?.label ?? String(value);
		if (filter?.type === 'boolean') return booleanFilterValue(value) ? 'Yes' : 'No';
		return String(value);
	}
</script>

{#if hasAnyActive}
	<div class="filter-chips" transition:slide={{ duration: 150 }}>
		{#each entries as [key, value]}
			{@const label = filters.find((filter) => filter.key === key)?.label ?? key}
			<span class="filter-chip">
				<span class="chip-label">{label}: {displayValue(key, value)}</span>
				<button type="button" class="chip-remove" onclick={() => onFilterChange(key, filters.find((filter) => filter.key === key)?.clearValue ?? '')} aria-label={`Remove ${label} filter`}><X size={12} aria-hidden="true" /></button>
			</span>
		{/each}
		<button type="button" class="clear-all-btn" onclick={onClearAll}>Clear all</button>
	</div>
{/if}

<style>
	.filter-chips { display: flex; flex-wrap: wrap; align-items: center; gap: 0.25rem; min-width: 0; }
	.filter-chip { display: inline-flex; align-items: center; gap: 0.25rem; padding: 0.15rem 0.35rem; border: 1px solid var(--shell-line); border-radius: var(--radius-xs); background: var(--shell-surface-muted); color: var(--shell-text-secondary); font-size: var(--chv-text-xs); }
	.chip-label { font-weight: 500; }
	.chip-remove, .clear-all-btn { display: inline-flex; min-height: 1.5rem; align-items: center; justify-content: center; border: 0; border-radius: var(--radius-xs); background: transparent; color: var(--shell-text-secondary); cursor: pointer; }
	.chip-remove { min-width: 1.5rem; padding: 0.125rem; }
	.chip-remove:hover, .clear-all-btn:hover { background: var(--content-hover); color: var(--shell-text); }
	.clear-all-btn { padding: 0.25rem 0.5rem; font-size: var(--chv-text-xs); font-weight: 500; }
	button:focus-visible { outline: 2px solid var(--content-focus); outline-offset: 2px; }
	@media (pointer: coarse) { .chip-remove, .clear-all-btn { min-height: var(--control-height-comfortable); min-width: var(--control-height-comfortable); } }
</style>

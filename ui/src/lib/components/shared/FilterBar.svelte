<script lang="ts">
	import { SlidersHorizontal, ChevronDown } from 'lucide-svelte';
	import FilterFields from './FilterFields.svelte';
	import ActiveFilterChips from './ActiveFilterChips.svelte';
	import type { FilterOption } from './filter-types.ts';

	export type { FilterOption } from './filter-types.ts';

	interface Props {
		filters: FilterOption[];
		activeFilters: Record<string, unknown>;
		onFilterChange: (key: string, value: unknown) => void;
		onClearAll: () => void;
	}

	let { filters, activeFilters, onFilterChange, onClearAll }: Props = $props();

	const uid = $props.id();
	const filterContentId = `${uid}-filter-content`;
	const filterInputId = (key: string) => `${uid}-filter-${key}`;

	let isExpanded = $state(false);
	const primaryFilter = $derived(filters.find((filter) => filter.type === 'text'));
	const advancedFilters = $derived(filters.filter((filter) => filter.key !== primaryFilter?.key));
	const advancedActiveCount = $derived(advancedFilters.filter((filter) => {
		const value = activeFilters[filter.key];
		return value !== undefined && value !== null && value !== '' && (value !== 'all' || filter.allIsActive === true);
	}).length);

	function handleFilterChange(key: string, e: Event) {
		const target = e.target as HTMLInputElement | HTMLSelectElement;
		let value: unknown = target.value;

		// Handle checkbox for boolean type
		if (target.type === 'checkbox') {
			value = (target as HTMLInputElement).checked;
		}
		if (target.tagName === 'SELECT' && target.value === '') {
			value = filters.find(f => f.key === key)?.clearValue ?? '';
		}

		onFilterChange(key, value);
	}

</script>

<div class="filter-bar">
	<div class="filter-toolbar">
		{#if primaryFilter}
			<div class="primary-filter">
				<label for={filterInputId(primaryFilter.key)} class="sr-only">{primaryFilter.label}</label>
				<input
					type="text"
					id={filterInputId(primaryFilter.key)}
					class="filter-input"
					placeholder={primaryFilter.placeholder ?? 'Search ' + primaryFilter.label.toLowerCase() + '...'}
					value={activeFilters[primaryFilter.key] ?? ''}
					oninput={(e) => handleFilterChange(primaryFilter.key, e)}
				/>
			</div>
		{/if}
		<ActiveFilterChips {filters} {activeFilters} primaryFilterKey={primaryFilter?.key} {onFilterChange} {onClearAll} />
		{#if advancedFilters.length > 0}
			<button
				type="button"
				class="filter-toggle"
				onclick={() => isExpanded = !isExpanded}
				aria-expanded={isExpanded}
				aria-controls={filterContentId}
			>
				<SlidersHorizontal size={14} aria-hidden="true" />
				<span>Filters</span>
				{#if advancedActiveCount > 0}<span class="filter-badge">{advancedActiveCount}</span>{/if}
				<span class:filter-chevron--open={isExpanded} class="filter-chevron" aria-hidden="true"><ChevronDown size={14} /></span>
			</button>
		{/if}
	</div>

	<div id={filterContentId} data-testid="filter-content" class="filter-content" class:expanded={isExpanded}>
		<FilterFields filters={advancedFilters} {activeFilters} filterInputId={filterInputId} onFilterChange={handleFilterChange} />
	</div>
</div>

<style>
	.filter-bar {
		min-width: 0;
		background: var(--content-surface);
	}

	.filter-toolbar { display: flex; align-items: center; flex-wrap: wrap; gap: 0.4rem; padding: 0.35rem; }
	.primary-filter { display: flex; flex: 1 1 14rem; min-width: min(12rem, 100%); }

	.filter-toggle {
		display: inline-flex;
		align-items: center;
		gap: 0.35rem;
		min-height: 2rem;
		padding: 0.25rem 0.5rem;
		background: var(--content-surface);
		border: 1px solid var(--content-control-border);
		border-radius: var(--radius-xs);
		color: var(--content-text);
		font-size: var(--chv-text-sm);
		font-weight: 500;
		white-space: nowrap;
		cursor: pointer;
	}

	.filter-toggle:hover {
		background: var(--content-hover);
	}

	.primary-filter .filter-input {
		width: 100%;
		min-height: var(--control-height-compact);
		padding: 0.25rem 0.5rem;
		border: 1px solid var(--content-control-border);
		border-radius: var(--radius-xs);
		background: var(--content-surface);
		color: var(--content-text);
		font-size: var(--chv-text-sm);
	}

	.filter-badge {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		min-width: 1.25rem;
		height: 1.25rem;
		padding: 0 0.375rem;
		background: var(--action-primary-bg);
		color: var(--action-primary-text);
		font-size: var(--chv-text-xs);
		font-weight: 600;
		border-radius: 9999px;
	}

	.filter-chevron { display: inline-flex; margin-left: 0.15rem; transition: transform var(--duration-fast) var(--ease-default); }
	.filter-chevron--open { transform: rotate(180deg); }

	.filter-content {
		display: none;
		padding: 0.6rem;
		border-top: 1px solid var(--content-border);
	}

	.filter-content.expanded { display: block; }

	.filter-input:focus { outline: 2px solid var(--content-focus); outline-offset: 1px; }
	@media (pointer: coarse) { .primary-filter .filter-input, .filter-toggle { min-height: var(--control-height-comfortable); } }
</style>

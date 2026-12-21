<script lang="ts">
	import type { FilterOption } from './filter-types.ts';

	interface Props {
		filters: FilterOption[];
		activeFilters: Record<string, unknown>;
		filterInputId: (key: string) => string;
		onFilterChange: (key: string, event: Event) => void;
	}

	let { filters, activeFilters, filterInputId, onFilterChange }: Props = $props();
</script>

<div class="filter-inputs">
	{#each filters as filter}
		<div class="filter-field">
			{#if filter.type === 'boolean'}
				<label class="filter-checkbox">
					<input
						type="checkbox"
						checked={activeFilters[filter.key] === true || activeFilters[filter.key] === 'true'}
						onchange={(event) => onFilterChange(filter.key, event)}
					/>
					<span>{filter.label}</span>
				</label>
			{:else}
				<label for={filterInputId(filter.key)} class="filter-label">{filter.label}</label>
				{#if filter.type === 'select'}
					<select id={filterInputId(filter.key)} class="filter-select" value={activeFilters[filter.key] ?? ''} onchange={(event) => onFilterChange(filter.key, event)}>
						<option value="">All</option>
						{#each filter.options ?? [] as option}<option value={option.value}>{option.label}</option>{/each}
					</select>
				{:else if filter.type === 'date'}
					<input id={filterInputId(filter.key)} type="date" class="filter-input" value={activeFilters[filter.key] ?? ''} onchange={(event) => onFilterChange(filter.key, event)} />
				{:else}
					<input id={filterInputId(filter.key)} type="text" class="filter-input" placeholder={filter.placeholder ?? `Filter by ${filter.label}`} value={activeFilters[filter.key] ?? ''} oninput={(event) => onFilterChange(filter.key, event)} />
				{/if}
			{/if}
		</div>
	{/each}
</div>

<style>
	.filter-inputs { display: flex; flex-wrap: wrap; gap: 0.75rem; }
	.filter-field { display: flex; flex: 1 1 9rem; min-width: 9rem; flex-direction: column; gap: 0.25rem; }
	.filter-label { color: var(--shell-text-secondary); font-size: var(--chv-text-xs); font-weight: 500; }
	.filter-select, .filter-input { min-height: var(--control-height-compact); padding: 0.25rem 0.5rem; border: 1px solid var(--content-control-border); border-radius: var(--radius-xs); background-color: var(--content-surface); color: var(--content-text); font-size: var(--chv-text-sm); }
	.filter-checkbox { display: flex; min-height: var(--control-height-compact); align-items: center; gap: 0.5rem; color: var(--shell-text-secondary); font-size: var(--chv-text-sm); }
	.filter-checkbox input { width: 1rem; height: 1rem; accent-color: var(--color-primary); }
	@media (max-width: 768px) { .filter-inputs { flex-direction: column; } .filter-field { min-width: 100%; } }
	@media (pointer: coarse) { .filter-input, .filter-select, .filter-checkbox { min-height: var(--control-height-comfortable); } }
</style>

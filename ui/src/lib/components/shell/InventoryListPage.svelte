<script lang="ts" generics="T extends Record<string, unknown>">
	import { onDestroy, type Snippet } from 'svelte';
	import PageHeaderWithAction from './PageHeaderWithAction.svelte';
	import InventoryTable from './InventoryTable.svelte';
	import InventoryPager from './InventoryPager.svelte';
	import FilterBar from '#lib/components/shared/FilterBar.svelte';
	import ErrorState from './ErrorState.svelte';
	import EmptyInfrastructureState from './EmptyInfrastructureState.svelte';
	import type { PageDefinition } from '#lib/shell/app-shell.ts';
	import type { TableSortState } from '#lib/components/shared/datatable/useTableSorting.ts';
	import type { ListPageMeta } from '#lib/webui/list-query.ts';
	import { createPageCanonicalizer } from '#lib/webui/page-canonicalization.ts';
	import { afterNavigate, beforeNavigate } from '$app/navigation';
	import { page as appPage } from '$app/state';
	import { ChevronDown, CircleHelp } from 'lucide-svelte';
	import Tooltip from '#lib/components/shared/Tooltip.svelte';

	interface FilterDef {
		key: string;
		label: string;
		type: 'text' | 'select' | 'boolean';
		placeholder?: string;
		options?: { value: string; label: string }[];
	}

	interface ColumnDef<T = unknown> {
		key: string;
		label: string;
		align?: 'left' | 'right' | 'center';
		sortable?: boolean;
		sortKey?: string;
	}

	interface Props {
		page: PageDefinition;
		headerActions?: Snippet;
		metrics: { label: string; value: number; trend?: number; color?: string; description?: string }[];
		filters: FilterDef[];
		activeFilters: Record<string, string>;
		onFilterChange: (key: string, value: unknown) => void;
		onClearFilters: () => void;
		state: 'ready' | 'empty' | 'error';
		stale?: boolean;
		emptyTitle: string;
		emptyDescription: string;
		emptyHint: string;
		emptyAction?: Snippet;
		columns: ColumnDef<T>[];
		rows: T[];
		rowHref: (row: T) => string;
		cell?: Snippet<[{ column: ColumnDef<T>, row: T }]>;
		sort?: TableSortState | null;
		onSortChange?: (sort: TableSortState) => void;
		pagination?: ListPageMeta;
		onPageChange?: (page: number) => void;
		tableToolbar?: Snippet;
		selectable?: boolean;
		selectedIds?: string[];
		rowId?: (row: T) => string;
		onSelectionChange?: (ids: string[]) => void;
		selectionLabel?: string;
		selectionRowLabel?: (row: T) => string;
		sidebar?: Snippet;
	}

	let {
		page,
		headerActions,
		metrics,
		filters,
		activeFilters,
		onFilterChange,
		onClearFilters,
		state,
		stale = false,
		emptyTitle,
		emptyDescription,
		emptyHint,
		emptyAction,
		columns,
		rows,
		rowHref,
		cell,
		sort = null,
		onSortChange,
		pagination,
		onPageChange,
		tableToolbar,
		selectable = false,
		selectedIds = [],
		rowId,
		onSelectionChange,
		selectionLabel = 'rows on this page',
		selectionRowLabel,
		sidebar
	}: Props = $props();

	const pageCanonicalizer = createPageCanonicalizer();
	afterNavigate(() => {
		pageCanonicalizer.sync(appPage.url, state, pagination);
	});
	beforeNavigate(({ to }) => {
		pageCanonicalizer.onBeforeNavigate(to?.url ?? null);
	});
	$effect(() => {
		// Live refreshes and invalidations rerun loaders without afterNavigate.
		pageCanonicalizer.sync(appPage.url, state, pagination);
	});
	onDestroy(() => {
		pageCanonicalizer.cancel();
	});
</script>

<div class="inventory-page" data-testid="inventory-list-page">
	<PageHeaderWithAction {page}>
		{#snippet actions()}
			{#if headerActions}
				{@render headerActions()}
			{/if}
		{/snippet}
	</PageHeaderWithAction>

	<div class="inventory-metrics" role="group" aria-label="Inventory counts" data-testid="inventory-metrics">
		{#each metrics as m}
			<span class="inventory-metric" data-scope={m.label.toLowerCase()}>
				<strong>{m.value}</strong>
				<span>{m.label}</span>
				{#if m.description}
					<Tooltip content={m.description}>
						{#snippet children(id)}
							<button type="button" class="inventory-metric-help" aria-label={`About ${m.label}`} aria-describedby={id}>
								<CircleHelp size={12} aria-hidden="true" />
							</button>
						{/snippet}
					</Tooltip>
				{/if}
			</span>
		{/each}
	</div>

	{#if stale}
		<div
			class="flex items-center gap-1.5 rounded-xs border border-(--color-warning, #b45309) bg-(--content-surface-muted) px-2 py-1 text-(length:--chv-text-xs) text-(--color-warning, #b45309)"
			role="status"
			data-testid="inventory-stale-notice"
		>
			Data may be stale — showing last known inventory while refresh is unavailable.
		</div>
	{/if}

	<div class="inventory-filter-surface">
		<FilterBar
			{filters}
			{activeFilters}
			onFilterChange={onFilterChange}
			onClearAll={onClearFilters}
		/>
	</div>

	{#if tableToolbar}
		<div class="inventory-actions">{@render tableToolbar()}</div>
	{/if}

	<section class="inventory-main" aria-label={page.title + ' results'}>
		<div class="inventory-table-area">
			{#if state === 'error'}
				<ErrorState />
			{:else if state === 'empty'}
				<EmptyInfrastructureState
					title={emptyTitle}
					description={emptyDescription}
					hint={emptyHint}
					action={emptyAction}
				/>
			{:else}
				<InventoryTable
					{columns}
					{rows}
					{rowHref}
					{cell}
					{sort}
					{onSortChange}
					{selectable}
					{selectedIds}
					{rowId}
					{onSelectionChange}
					{selectionLabel}
					{selectionRowLabel}
				/>
			{/if}
			{#if state !== 'error' && pagination && onPageChange}
				<div class="inventory-pager"><InventoryPager {pagination} {onPageChange} /></div>
			{/if}
		</div>
	</section>

	{#if sidebar}
		<details class="inventory-context">
			<summary>Additional inventory context <ChevronDown size={14} aria-hidden="true" /></summary>
			<div class="inventory-context__body">{@render sidebar()}</div>
		</details>
	{/if}
</div>

<style>
	.inventory-page { display: flex; flex-direction: column; gap: 0.25rem; min-width: 0; }
	.inventory-metrics { display: flex; flex-wrap: wrap; align-items: center; gap: 0; min-height: 1.5rem; color: var(--shell-text-muted); }
	.inventory-metric { display: inline-flex; align-items: baseline; gap: 0.3rem; padding: 0.05rem 0.55rem; border-right: 1px solid var(--shell-line); font-size: var(--chv-text-xs); }
	.inventory-metric:first-child { padding-left: 0; }
	.inventory-metric:last-child { border-right: 0; }
	.inventory-metric strong { color: var(--shell-text); font-size: var(--chv-text-sm); font-variant-numeric: tabular-nums; }
	.inventory-metric-help { display: inline-flex; width: 1.25rem; height: 1.25rem; align-items: center; justify-content: center; border: 0; border-radius: var(--radius-xs); background: transparent; color: var(--shell-text-muted); cursor: help; }
	.inventory-metric-help:hover { background: var(--content-hover); color: var(--shell-text); }
	.inventory-metric-help:focus-visible { outline: 2px solid var(--content-focus); outline-offset: 1px; }
	@media (pointer: coarse) { .inventory-metric-help { width: var(--control-height-comfortable); height: var(--control-height-comfortable); } }
	.inventory-filter-surface { overflow: visible; border: 1px solid var(--shell-line); border-radius: var(--radius-xs); background: var(--shell-surface); }
	.inventory-actions { display: flex; justify-content: flex-end; min-width: 0; }
	.inventory-main, .inventory-table-area { min-width: 0; }
	.inventory-pager { margin-top: 0.35rem; border-top: 1px solid var(--shell-line); }
	.inventory-context { border-top: 1px solid var(--shell-line); }
	.inventory-context summary { display: flex; width: fit-content; align-items: center; gap: 0.35rem; min-height: 2rem; color: var(--shell-text-muted); cursor: pointer; font-size: var(--chv-text-xs); }
	.inventory-context summary::-webkit-details-marker { display: none; }
	.inventory-context[open] summary :global(svg) { transform: rotate(180deg); }
	@media (pointer: coarse) { .inventory-context summary { min-height: var(--control-height-comfortable); } }
	.inventory-context__body { padding: 0.5rem 0 0.75rem; }
	.inventory-context__body :global(.support-area) { display: flex; flex-wrap: wrap; gap: 0.75rem; }
	.inventory-context__body :global(.support-area > *) { flex: 1 1 18rem; min-width: 0; }

	@media (max-width: 640px) {
		.inventory-metric { padding-inline: 0.4rem; }
		.inventory-actions { justify-content: flex-start; }
	}
</style>

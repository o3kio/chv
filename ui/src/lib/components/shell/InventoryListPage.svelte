<script lang="ts" generics="T extends Record<string, unknown>">
	import { onDestroy, type Snippet } from 'svelte';
	import PageHeaderWithAction from './PageHeaderWithAction.svelte';
	import InventoryTable from './InventoryTable.svelte';
	import InventoryPager from './InventoryPager.svelte';
	import FilterBar from '#lib/components/shared/FilterBar.svelte';
	import ErrorState from './ErrorState.svelte';
	import EmptyInfrastructureState from './EmptyInfrastructureState.svelte';
	import SectionCard from './SectionCard.svelte';
	import CompactMetricCard from '#lib/components/shared/CompactMetricCard.svelte';
	import type { PageDefinition } from '#lib/shell/app-shell.ts';
	import type { TableSortState } from '#lib/components/shared/datatable/useTableSorting.ts';
	import type { ListPageMeta } from '#lib/webui/list-query.ts';
	import { createPageCanonicalizer } from '#lib/webui/page-canonicalization.ts';
	import { afterNavigate, beforeNavigate } from '$app/navigation';
	import { page as appPage } from '$app/state';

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
		metrics: { label: string; value: number; trend?: number; color?: string }[];
		filters: FilterDef[];
		activeFilters: Record<string, string>;
		onFilterChange: (key: string, value: unknown) => void;
		onClearFilters: () => void;
		state: 'ready' | 'empty' | 'error';
		stale?: boolean;
		emptyTitle: string;
		emptyDescription: string;
		emptyHint: string;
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
		sidebar: Snippet;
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

<div class="flex flex-col gap-3">
	<PageHeaderWithAction {page}>
		{#snippet actions()}
			{#if headerActions}
				{@render headerActions()}
			{/if}
		{/snippet}
	</PageHeaderWithAction>

	<div class="grid gap-3" style="grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));">
		{#each metrics as m}
			<CompactMetricCard
				label={m.label}
				value={m.value}
				trend={m.trend ?? 0}
				color={m.color as 'primary' | 'accent' | 'success' | 'danger' | 'neutral' | 'warning' | undefined}
			/>
		{/each}
	</div>

	{#if stale}
		<div
			class="flex items-center gap-2 rounded-xs border border-(--color-warning, #b45309) bg-(--content-surface-muted) px-3 py-2 text-(length:--chv-text-xs) text-(--color-warning, #b45309)"
			role="status"
			data-testid="inventory-stale-notice"
		>
			Data may be stale — showing last known inventory while refresh is unavailable.
		</div>
	{/if}

	<div class="bg-(--bg-surface) border border-(--border-subtle) rounded-xs overflow-hidden">
		<FilterBar
			{filters}
			{activeFilters}
			onFilterChange={onFilterChange}
			onClearAll={onClearFilters}
		/>
	</div>

	<main class="grid gap-4 items-start grid-cols-[1fr_300px] max-[1100px]:grid-cols-1!">
		<section class="min-w-0">
			{#if tableToolbar}
				<div class="mb-2">{@render tableToolbar()}</div>
			{/if}
			{#if state === 'error'}
				<ErrorState />
			{:else if state === 'empty'}
				<EmptyInfrastructureState
					title={emptyTitle}
					description={emptyDescription}
					hint={emptyHint}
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
				<div class="mt-2 rounded-[0.35rem] border border-(--shell-line) bg-(--shell-surface)">
					<InventoryPager {pagination} {onPageChange} />
				</div>
			{/if}
		</section>

		<aside class="support-area">
			{@render sidebar()}
		</aside>
	</main>
</div>

<style>
	.support-area {
		display: flex;
		flex-direction: column;
		gap: 1rem;
		min-width: 0;
	}
</style>

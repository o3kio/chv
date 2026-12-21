<script lang="ts" generics="T extends Record<string, unknown>">
	import type { Snippet } from 'svelte';
	import StatusBadge from './StatusBadge.svelte';
	import type { ShellTone } from '#lib/shell/app-shell.ts';
	import { useTableSorting, type TableSortState } from '#lib/components/shared/datatable/useTableSorting.ts';
	import { useTableSelection } from '#lib/components/shared/datatable/useTableSelection.ts';

	interface Column {
		key: string;
		label: string;
		align?: 'left' | 'right' | 'center';
		sortable?: boolean;
		sortKey?: string;
	}

	interface BadgeData {
		label: string;
		tone: ShellTone;
		domain?: import('#lib/webui/status-visual.ts').StatusDomain;
		value?: string | null;
		source?: string;
	}

	interface Props {
		columns: Column[];
		rows: T[];
		rowHref?: (row: T) => string | null;
		emptySnippet?: Snippet;
		cell?: Snippet<[{ column: Column, row: T }]>;
		sort?: TableSortState | null;
		onSortChange?: (sort: TableSortState) => void;
		selectable?: boolean;
		selectedIds?: string[];
		rowId?: (row: T) => string;
		onSelectionChange?: (ids: string[]) => void;
		selectionLabel?: string;
		selectionRowLabel?: (row: T) => string;
	}

	let {
		columns,
		rows,
		rowHref,
		emptySnippet,
		cell,
		sort = null,
		onSortChange,
		selectable = false,
		selectedIds = [],
		rowId,
		onSelectionChange,
		selectionLabel = 'rows on this page',
		selectionRowLabel
	}: Props = $props();

	function selectionId(row: T): string {
		return (
			rowId?.(row) ??
			String((row as Record<string, unknown>).vm_id ?? (row as Record<string, unknown>).id ?? '')
		);
	}

	function selectionName(row: T): string {
		return selectionRowLabel?.(row) ?? String((row as Record<string, unknown>).name ?? selectionId(row));
	}

	const selection = useTableSelection<T>({
		get data() {
			return rows;
		},
		rowId: (row) => selectionId(row),
		get selectedIds() {
			return selectedIds;
		},
		onSelect: (ids) => onSelectionChange?.(ids)
	});

	let headerCheckbox = $state<HTMLInputElement | null>(null);
	$effect(() => {
		if (headerCheckbox) {
			headerCheckbox.indeterminate = selectable && selection.isIndeterminate;
		}
	});

	const sorting = useTableSorting({
		get sort() {
			return sort;
		},
		onSort: (next) => onSortChange?.(next)
	});

	function isBadge(val: unknown): val is BadgeData {
		return val !== null && typeof val === 'object' && 'tone' in val && 'label' in val;
	}
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div
	class="w-full overflow-x-auto border border-(--shell-line) rounded-xs bg-(--shell-surface) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
	role="region"
	aria-label="Inventory table"
	tabindex="0"
>
	{#if rows.length === 0}
		{#if emptySnippet}
			{@render emptySnippet()}
		{:else}
			<div class="p-8 text-center text-(--shell-text-muted) text-(length:--chv-text-sm)" role="status">No inventory matched current filters.</div>
		{/if}
	{:else}
		<table class="w-full border-collapse text-left">
			<thead>
				<tr>
					{#if selectable}
						<th
							class="inventory-checkbox-cell w-8 bg-(--shell-surface-muted) px-2 py-1 border-b border-(--shell-line) text-center"
							scope="col"
						>
							<label class="inventory-checkbox-hit">
								<input
									bind:this={headerCheckbox}
									type="checkbox"
									class="h-4 w-4 cursor-pointer align-middle accent-(--color-primary) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
									checked={selection.isAllSelected}
									onchange={() => selection.toggleAll()}
									aria-label={`Select all ${selectionLabel}`}
									title={`Select all ${selectionLabel}`}
								/>
							</label>
						</th>
					{/if}
					{#each columns as col}
						{@const field = col.sortKey ?? col.key}
						{@const isSortable = col.sortable === true && !!onSortChange}
						<th
						class="bg-(--shell-surface-muted) px-2 py-1 text-(length:--chv-text-xs) font-semibold text-(--shell-text-secondary) border-b border-(--shell-line) whitespace-nowrap {col.align === 'right' ? 'text-right' : col.align === 'center' ? 'text-center' : 'text-left'}"
							scope="col"
							aria-sort={isSortable ? sorting.getAriaSort(field) : undefined}
						>
							{#if isSortable}
								<button
									type="button"
									class="inventory-sort-button inline-flex min-h-6 min-w-6 items-center gap-1 rounded-sm font-semibold text-inherit hover:text-(--shell-text) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
									class:justify-end={col.align === 'right'}
									class:justify-center={col.align === 'center'}
									onclick={() => sorting.handleSort(field)}
									title={`Sort by ${col.label}`}
								>
									<span>{col.label}</span>
									<span aria-hidden="true" class="text-[0.65rem] leading-none">
										{sorting.getSortDirection(field) === 'asc' ? '↑' : sorting.getSortDirection(field) === 'desc' ? '↓' : '↕'}
									</span>
								</button>
							{:else}
								{col.label}
							{/if}
						</th>
					{/each}
				</tr>
			</thead>
			<tbody>
				{#each rows as row, rowIndex}
					<tr class="inventory-row hover:bg-(--content-hover) {rowIndex === rows.length - 1 ? "[&_td]:border-b-0" : ""} {selectable && selection.isRowSelected(row) ? 'bg-(--content-selected)' : ''}" data-testid="inventory-row">
						{#if selectable}
							<td class="inventory-checkbox-cell px-2 py-1 border-b border-(--shell-line) align-middle text-center">
								<label class="inventory-checkbox-hit">
									<input
										type="checkbox"
										class="h-4 w-4 cursor-pointer align-middle accent-(--color-primary) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
										checked={selection.isRowSelected(row)}
										onclick={(event) => selection.toggleRow(selectionId(row), event)}
										aria-label={`Select ${selectionName(row)}`}
									/>
								</label>
							</td>
						{/if}
						{#each columns as col, i}
							{@const val = (row as Record<string, unknown>)[col.key]}
							<td class="px-2 py-1 border-b border-(--shell-line) text-(length:--chv-text-sm) text-(--shell-text-secondary) align-middle whitespace-nowrap {col.align === 'right' ? 'text-right' : col.align === 'center' ? 'text-center' : 'text-left'}">
								{#if cell}
									{@render cell({ column: col, row })}
								{:else if i === 0 && rowHref?.(row)}
									<a href={rowHref(row)} class="text-(--shell-text) font-semibold no-underline hover:text-(--shell-accent) hover:underline">
										{val}
									</a>
								{:else if isBadge(val)}
						<StatusBadge
							label={val.label}
							tone={val.tone}
							domain={val.domain}
							value={val.value}
							source={val.source}
							domainLabelOverride={val.domain ? val.label : undefined}
						/>
								{:else}
									<span class="tabular-nums">{val}</span>
								{/if}
							</td>
						{/each}
					</tr>
				{/each}
			</tbody>
		</table>
	{/if}
</div>

<style>
	.inventory-row { height: var(--inventory-row-height-compact); }
	.inventory-row input[type='checkbox'] { min-width: 1rem; min-height: 1rem; }
	.inventory-checkbox-hit { display: inline-flex; align-items: center; justify-content: center; cursor: pointer; }
	@media (pointer: coarse) {
		.inventory-row { height: var(--inventory-row-height-comfortable); }
		.inventory-row :global(a) { display: inline-flex; align-items: center; min-width: var(--control-height-comfortable); min-height: var(--control-height-comfortable); }
		.inventory-checkbox-hit { min-width: var(--control-height-comfortable); min-height: var(--control-height-comfortable); }
		.inventory-checkbox-cell { min-width: var(--control-height-comfortable); }
		.inventory-sort-button { min-width: var(--control-height-comfortable); min-height: var(--control-height-comfortable); }
	}
</style>

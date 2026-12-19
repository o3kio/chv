<script lang="ts" generics="T extends Record<string, unknown>">
	import type { Snippet } from 'svelte';
	import StatusBadge from './StatusBadge.svelte';
	import type { ShellTone } from '#lib/shell/app-shell.ts';
	import { useTableSorting, type TableSortState } from '#lib/components/shared/datatable/useTableSorting.ts';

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
	}

	interface Props {
		columns: Column[];
		rows: T[];
		rowHref?: (row: T) => string | null;
		emptySnippet?: Snippet;
		cell?: Snippet<[{ column: Column, row: T }]>;
		sort?: TableSortState | null;
		onSortChange?: (sort: TableSortState) => void;
	}

	let { columns, rows, rowHref, emptySnippet, cell, sort = null, onSortChange }: Props = $props();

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
	class="w-full overflow-x-auto border border-(--shell-line) rounded-[0.35rem] bg-(--shell-surface) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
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
					{#each columns as col}
						{@const field = col.sortKey ?? col.key}
						{@const isSortable = col.sortable === true && !!onSortChange}
						<th
							class="bg-(--shell-surface-muted) px-3 py-[0.45rem] text-(length:--chv-text-xs) font-semibold uppercase tracking-wider text-(--shell-text-muted) border-b border-(--shell-line) whitespace-nowrap {col.align === 'right' ? 'text-right' : col.align === 'center' ? 'text-center' : 'text-left'}"
							scope="col"
							aria-sort={isSortable ? sorting.getAriaSort(field) : undefined}
						>
							{#if isSortable}
								<button
									type="button"
									class="inline-flex min-h-6 min-w-6 items-center gap-1 rounded-sm font-semibold uppercase tracking-wider text-inherit hover:text-(--shell-text) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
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
					<tr class="hover:bg-[rgba(143,90,42,0.02)] {rowIndex === rows.length - 1 ? "[&_td]:border-b-0" : ""}">
						{#each columns as col, i}
							{@const val = (row as Record<string, unknown>)[col.key]}
							<td class="px-3 py-[0.4rem] border-b border-(--shell-line) text-(length:--chv-text-sm) text-(--shell-text-secondary) align-middle whitespace-nowrap {col.align === 'right' ? 'text-right' : col.align === 'center' ? 'text-center' : 'text-left'}">
								{#if cell}
									{@render cell({ column: col, row })}
								{:else if i === 0 && rowHref?.(row)}
									<a href={rowHref(row)} class="text-(--shell-text) font-semibold no-underline hover:text-(--shell-accent) hover:underline">
										{val}
									</a>
								{:else if isBadge(val)}
									<StatusBadge label={val.label} tone={val.tone} />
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

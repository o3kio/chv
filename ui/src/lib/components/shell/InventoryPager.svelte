<script lang="ts">
	import { ChevronLeft, ChevronRight } from 'lucide-svelte';
	import {
		pageSummaryLabel,
		resultRangeLabel,
		type ListPageMeta
	} from '#lib/webui/list-query.ts';

	interface Props {
		pagination: ListPageMeta;
		onPageChange: (page: number) => void;
		disabled?: boolean;
	}

	let { pagination, onPageChange, disabled = false }: Props = $props();

	const rangeLabel = $derived(resultRangeLabel(pagination));
	const pageLabel = $derived(pageSummaryLabel(pagination));
	const canPrevious = $derived(!disabled && pagination.page > 1);
	const canNext = $derived(!disabled && pagination.page < pagination.totalPages);

	function go(delta: number) {
		const next = pagination.page + delta;
		if (next < 1 || next > pagination.totalPages) return;
		onPageChange(next);
	}
</script>

<div
	class="flex flex-wrap items-center justify-between gap-2 px-3 py-2 text-(length:--chv-text-xs) text-(--shell-text-muted)"
	data-testid="inventory-pager"
>
	<p class="m-0" role="status" aria-live="polite">{rangeLabel}</p>
	<nav class="flex flex-wrap items-center gap-2" aria-label="Inventory pagination">
		<span class="tabular-nums whitespace-nowrap" data-testid="pager-page-label">{pageLabel}</span>
		<div class="flex items-center gap-1">
			<button
				type="button"
				class="pager-button inline-flex min-h-7 min-w-7 items-center justify-center gap-1 rounded-xs border border-(--shell-line) bg-(--shell-surface-muted) px-1.5 py-0.5 text-(length:--chv-text-xs) font-medium text-(--shell-text-secondary) hover:text-(--shell-text) disabled:cursor-not-allowed disabled:opacity-50 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
				disabled={!canPrevious}
				aria-label="Previous page"
				onclick={() => go(-1)}
			>
				<ChevronLeft size={14} aria-hidden="true" />
				<span>Previous</span>
			</button>
			<button
				type="button"
				class="pager-button inline-flex min-h-7 min-w-7 items-center justify-center gap-1 rounded-xs border border-(--shell-line) bg-(--shell-surface-muted) px-1.5 py-0.5 text-(length:--chv-text-xs) font-medium text-(--shell-text-secondary) hover:text-(--shell-text) disabled:cursor-not-allowed disabled:opacity-50 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
				disabled={!canNext}
				aria-label="Next page"
				onclick={() => go(1)}
			>
				<span>Next</span>
				<ChevronRight size={14} aria-hidden="true" />
			</button>
		</div>
	</nav>
</div>

<style>
	@media (pointer: coarse) { .pager-button { min-height: 2.5rem; min-width: 2.5rem; } }
</style>

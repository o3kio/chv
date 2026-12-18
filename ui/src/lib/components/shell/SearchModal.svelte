<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { goto } from '$app/navigation';
	import { Search, X } from 'lucide-svelte';
	import FocusTrap from '#lib/components/shared/FocusTrap.svelte';
	import {
		openSearch,
		closeSearch,
		searchDebounced,
		addToRecentSearches,
		clearRecentSearches,
		getIsOpen,
		getSearchQuery,
		setSearchQuery,
		getRecentSearches,
		type SearchResult,
		type SearchItem
	} from '#lib/stores/search.svelte.ts';
	import SearchResultsList from './SearchResultsList.svelte';

	interface Props {
		open?: boolean;
	}

	let { open = $bindable(false) }: Props = $props();

	let results = $state<SearchResult[]>([]);
	let selectedIndex = $state(0);
	let inputRef = $state<HTMLInputElement | null>(null);
	let resultsContainerRef = $state<HTMLDivElement | null>(null);

	let query = $derived(getSearchQuery());
	let recent = $derived(getRecentSearches());
	let hasQuery = $derived(query.trim().length > 0);
	let allItems: SearchItem[] = $derived(hasQuery ? results.map((result) => result.item) : recent);

	// Sync local open state to the global store (one direction only).
	$effect(() => {
		if (open !== getIsOpen()) {
			if (open) openSearch();
			else closeSearch();
		}
	});

	function handleInput(event: Event) {
		const value = (event.target as HTMLInputElement).value;
		setSearchQuery(value);
		selectedIndex = 0;

		if (value.trim()) {
			searchDebounced(value, (searchResults) => {
				results = searchResults;
			});
		} else {
			results = [];
		}
	}

	function handleKeyDown(event: KeyboardEvent) {
		if (!open) return;
		const target = event.target as HTMLElement | null;
		if (target?.closest('button, a')) return;
		switch (event.key) {
			case 'ArrowDown':
				event.preventDefault();
				if (allItems.length > 0) {
					selectedIndex = Math.min(selectedIndex + 1, allItems.length - 1);
					scrollToSelected();
				}
				break;
			case 'ArrowUp':
				event.preventDefault();
				selectedIndex = Math.max(selectedIndex - 1, 0);
				scrollToSelected();
				break;
			case 'Enter': {
				event.preventDefault();
				const selected = allItems[selectedIndex];
				if (selected) selectItem(selected);
				break;
			}
			case 'Home':
				event.preventDefault();
				selectedIndex = 0;
				scrollToSelected();
				break;
			case 'End':
				event.preventDefault();
				if (allItems.length > 0) {
					selectedIndex = allItems.length - 1;
					scrollToSelected();
				}
				break;
		}
	}

	function scrollToSelected() {
		tick().then(() => {
			const selectedEl = resultsContainerRef?.querySelector(`[data-index="${selectedIndex}"]`);
			selectedEl?.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
		});
	}

	function selectItem(item: SearchItem) {
		addToRecentSearches(item);
		handleClose();
		if (item.route) goto(item.route);
	}

	function handleClose() {
		open = false;
		closeSearch();
		results = [];
		selectedIndex = 0;
		setSearchQuery('');
	}

	function clearSearch() {
		setSearchQuery('');
		results = [];
		inputRef?.focus();
	}

	onMount(() => {
		if (open) tick().then(() => inputRef?.focus());
	});
</script>

{#if open}
	<FocusTrap active={open} onEscape={handleClose}>
		<div class="fixed inset-0 z-50 flex items-center justify-center p-4">
			<!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
			<div class="absolute inset-0 bg-black/50" aria-hidden="true" onclick={handleClose}></div>

			<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
			<div
				role="dialog"
				aria-modal="true"
				tabindex="-1"
				aria-label="Global search"
				onkeydown={handleKeyDown}
				class="relative flex max-h-[calc(100dvh-2rem)] w-full max-w-2xl flex-col overflow-hidden rounded-lg bg-(--bg-surface) shadow-2xl"
			>
				<div class="flex shrink-0 items-center gap-3 border-b border-(--border-subtle) px-4 py-3">
					<Search size={20} class="shrink-0 text-(--shell-text-muted)" aria-hidden="true" />
					<input
						bind:this={inputRef}
						type="text"
						value={query}
						oninput={handleInput}
						data-focus-initial
						placeholder="Search instances, hosts, images, networks..."
						class="min-w-0 flex-1 rounded-xs bg-transparent text-base outline-hidden placeholder:text-(--shell-text-muted) focus-visible:ring-2 focus-visible:ring-primary/50"
						aria-label="Search"
						aria-autocomplete="list"
						aria-controls="search-results"
						aria-activedescendant={allItems.length > 0 ? `search-item-${selectedIndex}` : undefined}
					/>
					{#if query}
						<button
							type="button"
							onclick={clearSearch}
							class="grid h-10 w-10 shrink-0 place-items-center rounded-sm text-(--shell-text-muted) hover:bg-(--bg-surface-muted) hover:text-(--shell-text-secondary)"
							aria-label="Clear search"
						>
							<X size={16} aria-hidden="true" />
						</button>
					{/if}
					<kbd class="hidden sm:inline-flex items-center gap-1 px-2 py-1 text-xs font-mono bg-(--bg-surface-muted) text-(--shell-text-secondary) rounded-sm border border-(--border-subtle)">
						ESC
					</kbd>
				</div>

				<div
					bind:this={resultsContainerRef}
					id="search-results"
					class="min-h-0 max-h-[60vh] overflow-y-auto"
					role="listbox"
					aria-label="Search results"
				>
					<SearchResultsList
						{query}
						{results}
						{recent}
						{selectedIndex}
						onSelect={selectItem}
						onClearRecent={clearRecentSearches}
					/>
				</div>

				<div class="flex shrink-0 items-center justify-between gap-3 border-t border-(--border-subtle) bg-(--bg-surface-muted) px-4 py-2 text-xs text-(--shell-text-secondary)">
					<div class="flex items-center gap-3">
						<span class="flex items-center gap-1">
							<kbd class="px-1.5 py-0.5 bg-(--bg-surface) rounded-sm border border-(--border-subtle)">↑↓</kbd>
							<span>Navigate</span>
						</span>
						<span class="flex items-center gap-1">
							<kbd class="px-1.5 py-0.5 bg-(--bg-surface) rounded-sm border border-(--border-subtle)">↵</kbd>
							<span>Select</span>
						</span>
					</div>
					<div>
						<span>{allItems.length} item{allItems.length !== 1 ? 's' : ''}</span>
					</div>
				</div>
			</div>
		</div>
	</FocusTrap>
{/if}

<style>
	:global(.search-highlight) {
		background-color: rgba(59, 130, 246, 0.2);
		color: rgb(29, 78, 216);
		font-weight: 500;
		border-radius: 2px;
		padding: 0 1px;
	}
</style>

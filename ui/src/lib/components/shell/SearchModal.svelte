<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { goto } from '$app/navigation';
	import { Search, X } from 'lucide-svelte';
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
	let isVisible = $state(false);
	let isClosing = $state(false);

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
		switch (event.key) {
			case 'Escape':
				event.preventDefault();
				handleClose();
				break;
			case 'ArrowDown':
				event.preventDefault();
				selectedIndex = Math.min(selectedIndex + 1, allItems.length - 1);
				scrollToSelected();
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
				selectedIndex = allItems.length - 1;
				scrollToSelected();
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
		if (isClosing) return;
		isClosing = true;

		setTimeout(() => {
			isVisible = false;
			open = false;
			closeSearch();
			results = [];
			selectedIndex = 0;
			setSearchQuery('');
			isClosing = false;
		}, 150);
	}

	function handleBackdropClick(event: MouseEvent) {
		if (event.target === event.currentTarget) handleClose();
	}

	// Focus the input when the modal opens.
	$effect(() => {
		if (open && !isVisible) {
			tick().then(() => {
				isVisible = true;
				inputRef?.focus();
			});
		}
	});

	onMount(() => {
		if (open) tick().then(() => inputRef?.focus());
	});
</script>

{#if open}
	<!-- Backdrop -->
	<!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
	<div
		class="fixed inset-0 z-50 bg-black/50 flex items-start justify-center pt-[15vh] transition-opacity duration-150"
		class:opacity-0={!isVisible || isClosing}
		class:opacity-100={isVisible && !isClosing}
		onclick={handleBackdropClick}
		aria-hidden="true"
	>
		<div
			role="dialog"
			aria-modal="true"
			tabindex="-1"
			aria-label="Global search"
			class="w-full max-w-2xl mx-4 bg-(--bg-surface) rounded-lg shadow-2xl overflow-hidden transition-all duration-150"
			class:scale-95={!isVisible || isClosing}
			class:scale-100={isVisible && !isClosing}
			class:opacity-0={!isVisible || isClosing}
			class:opacity-100={isVisible && !isClosing}
			onclick={(e) => e.stopPropagation()}
		>
			<div class="flex items-center gap-3 px-4 py-3 border-b border-(--border-subtle)">
				<Search size={20} class="text-(--shell-text-muted) shrink-0" />
				<input
					bind:this={inputRef}
					type="text"
					value={query}
					oninput={handleInput}
					onkeydown={handleKeyDown}
					placeholder="Search VMs, images, networks..."
					class="flex-1 bg-transparent text-base outline-hidden placeholder:text-(--shell-text-muted)"
					aria-label="Search"
					aria-autocomplete="list"
					aria-controls="search-results"
					aria-activedescendant={allItems.length > 0
						? `search-item-${selectedIndex}`
						: undefined}
				/>
				{#if query}
					<button
						type="button"
						onclick={() => {
							setSearchQuery('');
							results = [];
							inputRef?.focus();
						}}
						class="p-1 rounded-sm hover:bg-(--bg-surface-muted) text-(--shell-text-muted) hover:text-(--shell-text-secondary)"
						aria-label="Clear search"
					>
						<X size={16} />
					</button>
				{/if}
				<kbd
					class="hidden sm:inline-flex items-center gap-1 px-2 py-1 text-xs font-mono bg-(--bg-surface-muted) text-(--shell-text-secondary) rounded-sm border border-(--border-subtle)"
				>
					ESC
				</kbd>
			</div>

			<div
				bind:this={resultsContainerRef}
				id="search-results"
				class="max-h-[60vh] overflow-y-auto"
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

			<div
				class="px-4 py-2 bg-(--bg-surface-muted) border-t border-(--border-subtle) flex items-center justify-between text-xs text-(--shell-text-secondary)"
			>
				<div class="flex items-center gap-3">
					<span class="flex items-center gap-1">
						<kbd
							class="px-1.5 py-0.5 bg-(--bg-surface) rounded-sm border border-(--border-subtle)"
						>
							↑↓
						</kbd>
						<span>Navigate</span>
					</span>
					<span class="flex items-center gap-1">
						<kbd
							class="px-1.5 py-0.5 bg-(--bg-surface) rounded-sm border border-(--border-subtle)"
						>
							↵
						</kbd>
						<span>Select</span>
					</span>
				</div>
				<div>
					<span>{allItems.length} item{allItems.length !== 1 ? 's' : ''}</span>
				</div>
			</div>
		</div>
	</div>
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

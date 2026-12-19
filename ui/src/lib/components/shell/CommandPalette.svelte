<script lang="ts">
	import { goto } from '$app/navigation';
	import { tick } from 'svelte';
	import FocusTrap from '#lib/components/shared/FocusTrap.svelte';
	import CommandPaletteCoverage from './CommandPaletteCoverage.svelte';
	import CommandPaletteResults from './CommandPaletteResults.svelte';
	import { closeCommandPalette, getIsOpen } from '#lib/stores/commandPalette.svelte.ts';
	import { applyRouteIntentToHref, currentLocationUrl } from '#lib/shell/route-intent.ts';
	import {
		addToRecentSearches,
		clearRecentSearches,
		findIndexedItem,
		getCommandActions,
		getGroupedResults,
		getRecentSearches,
		getSearchCoverage,
		isResourceSearchItem,
		removeFromRecentSearches,
		search,
		setSearchQuery,
		typeLabels,
		type SearchItem,
		type SearchResult
	} from '#lib/stores/search.svelte.ts';
	import { Search } from 'lucide-svelte';

	const isOpen = $derived(getIsOpen());
	const coverage = $derived(getSearchCoverage());
	const recent = $derived(getRecentSearches());
	let query = $state('');
	let selectedIndex = $state(0);
	let notice = $state('');
	let inputRef = $state<HTMLInputElement | null>(null);
	let resultsRef = $state<HTMLDivElement | null>(null);

	const queryResults = $derived(query.trim() ? search(query) : []);
	const displayGroups = $derived.by(() => {
		if (!query.trim()) {
			const groups: { label: string; results: SearchResult[] }[] = [];
			const recentResults = recent.map((item) => ({
				item: findIndexedItem(item.type, item.id) ?? item,
				score: 0
			}));
			if (recentResults.length > 0) {
				groups.push({ label: 'Recent', results: recentResults });
			}
			const recentKeys = new Set(recent.map((item) => `${item.type}:${item.id}`));
			const actionResults = getCommandActions()
				.filter((item) => !recentKeys.has(`${item.type}:${item.id}`))
				.map((item) => ({ item, score: 0 }));
			if (actionResults.length > 0) {
				groups.push({ label: 'Actions', results: actionResults });
			}
			return groups;
		}
		return Array.from(getGroupedResults(queryResults).entries()).map(([type, results]) => ({
			label: typeLabels[type],
			results
		}));
	});
	const flatItems = $derived(displayGroups.flatMap((group) => group.results.map((r) => r.item)));
	const showClearRecent = $derived(query.trim() === '' && recent.length > 0);
	const emptyMessage = $derived.by(() => {
		const trimmed = query.trim();
		if (!trimmed) return 'No commands available';
		if (!coverage.inventoryLoaded && (coverage.inventoryLoading || coverage.inventoryError)) {
			return `No results in pages and actions for "${trimmed}". Authorized Hosts and Instances are not fully searchable yet.`;
		}
		return `No results found for "${trimmed}"`;
	});

	function close() {
		closeCommandPalette();
		query = '';
		selectedIndex = 0;
		notice = '';
	}

	async function navigateTo(href: string) {
		close();
		await tick();
		await goto(href, { reset: false });
	}

	async function execute(item: SearchItem) {
		notice = '';
		if (
			isResourceSearchItem(item) &&
			coverage.inventoryLoaded &&
			!findIndexedItem(item.type, item.id)
		) {
			removeFromRecentSearches(item);
			notice = `${typeLabels[item.type]} "${item.name}" is no longer in the loaded inventory. Open ${typeLabels[item.type]} to confirm the current list.`;
			return;
		}
		addToRecentSearches(item);
		const route = item.route;
		close();
		await tick();
		if (route) {
			await goto(applyRouteIntentToHref(route, currentLocationUrl()), { reset: false });
		}
	}

	function handleKeyDown(event: KeyboardEvent) {
		if (!isOpen) return;
		const target = event.target as HTMLElement | null;
		if (target?.closest('button, a')) return;
		switch (event.key) {
			case 'ArrowDown':
				event.preventDefault();
				if (flatItems.length > 0) {
					selectedIndex = Math.min(selectedIndex + 1, flatItems.length - 1);
					scrollToSelected();
				}
				break;
			case 'ArrowUp':
				event.preventDefault();
				if (flatItems.length > 0) {
					selectedIndex = Math.max(selectedIndex - 1, 0);
					scrollToSelected();
				}
				break;
			case 'Enter':
				event.preventDefault();
				if (flatItems[selectedIndex]) void execute(flatItems[selectedIndex]);
				break;
			case 'Home':
				event.preventDefault();
				if (flatItems.length > 0) {
					selectedIndex = 0;
					scrollToSelected();
				}
				break;
			case 'End':
				event.preventDefault();
				if (flatItems.length > 0) {
					selectedIndex = flatItems.length - 1;
					scrollToSelected();
				}
				break;
		}
	}

	function scrollToSelected() {
		tick().then(() => {
			const el = resultsRef?.querySelector(`[data-index="${selectedIndex}"]`);
			if (el) el.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
		});
	}

	function handleInput(event: Event) {
		query = (event.target as HTMLInputElement).value;
		setSearchQuery(query);
		selectedIndex = 0;
		notice = '';
	}

	function handleClearRecent() {
		clearRecentSearches();
		selectedIndex = 0;
		inputRef?.focus();
	}

	$effect(() => {
		if (!isOpen) {
			query = '';
			selectedIndex = 0;
			notice = '';
			return;
		}
		if (flatItems.length === 0) {
			selectedIndex = 0;
		} else if (selectedIndex >= flatItems.length || selectedIndex < 0) {
			selectedIndex = 0;
		}
	});
</script>

{#if isOpen}
	<FocusTrap active={isOpen} onEscape={close}>
		<div class="fixed inset-0 z-50 flex items-center justify-center p-4">
			<!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
			<div class="absolute inset-0 bg-black/50" aria-hidden="true" onclick={close}></div>

			<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
			<div
				role="dialog"
				aria-modal="true"
				tabindex="-1"
				aria-label="Command palette"
				onkeydown={handleKeyDown}
				class="relative flex max-h-[calc(100dvh-2rem)] w-full max-w-xl flex-col overflow-hidden rounded-md bg-(--shell-surface) shadow-[0_4px_16px_rgba(0,0,0,0.15)]"
			>
				<div class="flex items-center gap-3 px-4 py-3 border-b border-(--border-subtle)">
					<Search size={18} class="shrink-0 text-(--shell-text-muted)" aria-hidden="true" />
					<input
						bind:this={inputRef}
						type="text"
						value={query}
						oninput={handleInput}
						data-focus-initial
						placeholder="Type a command or search..."
						class="min-w-0 flex-1 rounded-xs bg-transparent text-(length:--chv-text-base) text-(--shell-text) placeholder:text-(--shell-text-muted) focus:outline-hidden focus-visible:ring-2 focus-visible:ring-primary/50"
						aria-label="Command search"
						aria-autocomplete="list"
						aria-controls="command-results"
						aria-activedescendant={flatItems.length > 0 ? `cmd-item-${selectedIndex}` : undefined}
					/>
					<kbd class="hidden sm:inline-flex items-center px-2 py-1 text-(length:--chv-text-xs) font-mono text-(--shell-text-muted) bg-(--shell-surface-muted) rounded-xs border border-(--border-subtle)">ESC</kbd>
				</div>
				<CommandPaletteCoverage {coverage} onNavigate={navigateTo} />
				{#if showClearRecent}
					<div class="flex items-center justify-end border-b border-(--border-subtle) px-4 py-1.5">
						<button
							type="button"
							class="inline-flex min-h-6 items-center rounded-xs px-1.5 text-(length:--chv-text-xs) font-medium text-(--shell-text-muted) underline underline-offset-2 hover:text-(--shell-text) focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-primary/50"
							onclick={handleClearRecent}
						>
							Clear recent
						</button>
					</div>
				{/if}
				<div
					bind:this={resultsRef}
					id="command-results"
					class="min-h-0 overflow-y-auto max-h-[50vh]"
					role="listbox"
					aria-label="Commands and resources"
				>
					<CommandPaletteResults
						groups={displayGroups}
						{query}
						{selectedIndex}
						{notice}
						{emptyMessage}
						onSelect={execute}
					/>
				</div>
				<div class="flex shrink-0 items-center justify-between gap-3 border-t border-(--border-subtle) bg-(--shell-surface-muted) px-4 py-2 text-(length:--chv-text-xs) text-(--shell-text-muted)">
					<div class="flex items-center gap-3">
						<span class="flex items-center gap-1"><kbd class="px-1.5 py-0.5 bg-(--shell-surface) rounded-xs border border-(--border-subtle)">↑↓</kbd><span>Navigate</span></span>
						<span class="flex items-center gap-1"><kbd class="px-1.5 py-0.5 bg-(--shell-surface) rounded-xs border border-(--border-subtle)">↵</kbd><span>Select</span></span>
					</div>
					<div><span>{flatItems.length} item{flatItems.length !== 1 ? 's' : ''}</span></div>
				</div>
			</div>
		</div>
	</FocusTrap>
{/if}

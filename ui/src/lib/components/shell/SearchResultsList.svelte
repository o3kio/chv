<script lang="ts">
	import { Clock, Server, Image, Network, FileText } from 'lucide-svelte';
	import {
		typeLabels,
		highlightMatches,
		getGroupedResults,
		type SearchItemType,
		type SearchItem,
		type SearchResult
	} from '#lib/stores/search.svelte.ts';

	interface Props {
		query: string;
		results: SearchResult[];
		recent: SearchItem[];
		selectedIndex: number;
		onSelect: (item: SearchItem) => void;
		onClearRecent: () => void;
	}

	let { query, results, recent, selectedIndex, onSelect, onClearRecent }: Props = $props();

	const hasQuery = $derived(query.trim().length > 0);
	const groupedEntries = $derived(Array.from(getGroupedResults(results).entries()));

	function getGlobalIndex(type: SearchItemType, indexInGroup: number): number {
		let count = 0;
		for (const [groupType, typeResults] of groupedEntries) {
			if (groupType === type) return count + indexInGroup;
			count += typeResults.length;
		}
		return 0;
	}

	function getIconComponent(type: SearchItemType) {
		switch (type) {
			case 'vm':
				return Server;
			case 'image':
				return Image;
			case 'network':
				return Network;
			case 'page':
			default:
				return FileText;
		}
	}

	function getIconColor(type: SearchItemType): string {
		switch (type) {
			case 'vm':
				return 'text-(--color-info)';
			case 'image':
				return 'text-(--color-primary)';
			case 'network':
				return 'text-(--color-success)';
			case 'page':
			default:
				return 'text-(--shell-text-secondary)';
		}
	}
</script>

{#if hasQuery}
	{#if results.length === 0}
		<div class="px-4 py-8 text-center text-(--shell-text-secondary)">
			<p>No results found for "{query}"</p>
			<p class="text-sm mt-1 text-(--shell-text-muted)">Try a different search term</p>
		</div>
	{:else}
		{#each groupedEntries as [type, typeResults]}
			<div class="py-2">
				<div
					class="px-4 py-1.5 text-xs font-semibold text-(--shell-text-secondary) uppercase tracking-wider bg-(--content-surface-muted)"
				>
					{typeLabels[type]}
				</div>
				{#each typeResults as result, i}
					{@const globalIndex = getGlobalIndex(type, i)}
					{@const Icon = getIconComponent(type)}
					<button
						type="button"
						id="search-item-{globalIndex}"
						data-index={globalIndex}
						role="option"
						aria-selected={selectedIndex === globalIndex}
						class="w-full min-h-11 px-4 py-2.5 flex items-center gap-3 text-left hover:bg-(--content-hover) transition-colors"
						class:bg-[var(--content-selected)]={selectedIndex === globalIndex}
						onclick={() => onSelect(result.item)}
					>
						<Icon size={18} class={getIconColor(type)} />
						<div class="flex-1 min-w-0">
							<div class="text-sm font-medium text-(--shell-text) truncate">
								{@html highlightMatches(result.item.name, result.matches, 'name')}
							</div>
							{#if result.item.description}
								<div class="text-xs text-(--shell-text-secondary) truncate">
									{@html highlightMatches(result.item.description, result.matches, 'description')}
								</div>
							{/if}
						</div>
						{#if result.item.route}
							<span class="text-xs text-(--shell-text-muted) hidden sm:block">→</span>
						{/if}
					</button>
				{/each}
			</div>
		{/each}
	{/if}
{:else if recent.length > 0}
	<div class="py-2">
		<div class="px-4 py-1.5 flex items-center justify-between">
			<span class="text-xs font-semibold text-(--shell-text-secondary) uppercase tracking-wider">
				Recent
			</span>
			<button
				type="button"
				onclick={onClearRecent}
				class="text-xs text-(--shell-text-muted) hover:text-(--shell-text-secondary)"
			>
				Clear
			</button>
		</div>
		{#each recent as item, i}
			{@const Icon = getIconComponent(item.type)}
			<button
				type="button"
				id="search-item-{i}"
				data-index={i}
				role="option"
				aria-selected={selectedIndex === i}
				class="w-full min-h-11 px-4 py-2.5 flex items-center gap-3 text-left hover:bg-(--content-hover) transition-colors"
				class:bg-[var(--content-selected)]={selectedIndex === i}
				onclick={() => onSelect(item)}
			>
				<Clock size={18} class="text-(--shell-text-muted)" />
				<Icon size={18} class={getIconColor(item.type)} />
				<div class="flex-1 min-w-0">
					<div class="text-sm font-medium text-(--shell-text) truncate">{item.name}</div>
					{#if item.description}
						<div class="text-xs text-(--shell-text-secondary) truncate">{item.description}</div>
					{/if}
				</div>
				<span class="text-xs text-(--shell-text-muted) hidden sm:block">
					{typeLabels[item.type]}
				</span>
			</button>
		{/each}
	</div>
{:else}
	<div class="px-4 py-6">
		<p class="text-sm text-(--shell-text-secondary) mb-3">Type to search or try:</p>
		<div class="flex flex-wrap gap-2">
			<kbd
				class="px-2 py-1 text-xs bg-(--content-surface-muted) text-(--shell-text-secondary) rounded-sm border border-(--content-border)"
			>
				instance
			</kbd>
			<kbd
				class="px-2 py-1 text-xs bg-(--content-surface-muted) text-(--shell-text-secondary) rounded-sm border border-(--content-border)"
			>
				image
			</kbd>
			<kbd
				class="px-2 py-1 text-xs bg-(--content-surface-muted) text-(--shell-text-secondary) rounded-sm border border-(--content-border)"
			>
				network
			</kbd>
		</div>
	</div>
{/if}

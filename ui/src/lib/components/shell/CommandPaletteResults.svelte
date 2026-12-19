<script lang="ts">
	import { Command, FileText, Image, Network, Server } from 'lucide-svelte';
	import {
		typeLabels,
		typeSingularLabels,
		type SearchItem,
		type SearchItemType,
		type SearchResult
	} from '#lib/stores/search.svelte.ts';

	interface PaletteGroup {
		label: string;
		results: SearchResult[];
	}

	interface Props {
		groups: PaletteGroup[];
		query: string;
		selectedIndex: number;
		notice: string;
		emptyMessage: string;
		onSelect: (item: SearchItem) => void;
	}

	let {
		groups,
		query,
		selectedIndex,
		notice,
		emptyMessage,
		onSelect
	}: Props = $props();

	const indexedGroups = $derived.by(() => {
		let offset = 0;
		return groups.map((group) => {
			const start = offset;
			offset += group.results.length;
			return { ...group, start };
		});
	});
	const total = $derived(groups.reduce((count, group) => count + group.results.length, 0));

	function iconFor(type: SearchItemType) {
		switch (type) {
			case 'action':
				return Command;
			case 'vm':
			case 'node':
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
</script>

{#if notice}
	<div
		class="mx-4 mt-3 rounded-xs border border-(--status-warning-border, var(--border-subtle)) bg-(--status-warning-bg, var(--shell-surface-muted)) px-3 py-2 text-(length:--chv-text-xs) text-(--shell-text)"
		role="status"
	>
		{notice}
	</div>
{/if}

{#if total === 0}
	<div class="px-4 py-8 text-center text-(--shell-text-muted)">
		<p class="text-(length:--chv-text-sm)">{emptyMessage}</p>
		{#if query.trim()}
			<p class="mt-1 text-(length:--chv-text-xs)">Try a different search term.</p>
		{/if}
	</div>
{:else}
	{#each indexedGroups as group}
		<div class="px-3 py-1.5 flex items-center justify-between gap-3 text-(length:--chv-text-xs) font-bold uppercase tracking-wider text-(--shell-text-muted) bg-(--shell-surface-muted)">
			<span>{group.label}</span>
		</div>
		{#each group.results as result, i}
			{@const item = result.item}
			{@const globalIndex = group.start + i}
			{@const Icon = iconFor(item.type)}
			<button
				type="button"
				id="cmd-item-{globalIndex}"
				data-index={globalIndex}
				role="option"
				aria-selected={selectedIndex === globalIndex}
				class="flex min-h-11 w-full items-center gap-3 px-4 py-2.5 text-left transition-colors duration-100"
				class:bg-[var(--shell-accent-soft)]={selectedIndex === globalIndex}
				onclick={() => onSelect(item)}
			>
				<Icon size={16} class="shrink-0 text-(--shell-text-muted)" aria-hidden="true" />
				<span class="flex-1 min-w-0">
					<span class="flex items-center gap-2">
						<span class="truncate text-(length:--chv-text-sm) font-medium text-(--shell-text)">{item.name}</span>
						<span class="shrink-0 rounded-xs border border-(--border-subtle) px-1 text-[10px] uppercase tracking-wide text-(--shell-text-muted)">
							{typeSingularLabels[item.type]}
						</span>
					</span>
					{#if item.resourceId || item.hostContext}
						<span class="mt-0.5 flex flex-wrap gap-x-2 text-(length:--chv-text-xs) text-(--shell-text-muted)">
							{#if item.resourceId}<span>ID: {item.resourceId}</span>{/if}
							{#if item.hostContext}<span>{item.hostContext}</span>{/if}
							{#if item.description}<span>{item.description}</span>{/if}
						</span>
					{:else if item.description}
						<span class="mt-0.5 block truncate text-(length:--chv-text-xs) text-(--shell-text-muted)">
							{item.description}
						</span>
					{/if}
				</span>
				<span class="sr-only">{typeLabels[item.type]}</span>
			</button>
		{/each}
	{/each}
{/if}

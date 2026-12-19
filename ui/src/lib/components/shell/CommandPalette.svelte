<script lang="ts">
	import { goto } from '$app/navigation';
	import { tick } from 'svelte';
	import FocusTrap from '#lib/components/shared/FocusTrap.svelte';
	import { closeCommandPalette, getIsOpen } from '#lib/stores/commandPalette.svelte.ts';
	import { Box, Server, Network, HardDrive, Settings, Activity, Plus, Search } from 'lucide-svelte';

	interface Command { id: string; title: string; category: string; href: string; icon: typeof Box; }

	const commands: Command[] = [
		{ id: 'go-vms', title: 'Go to Instances', category: 'Navigation', href: '/vms', icon: Box },
		{ id: 'go-nodes', title: 'Go to Hosts', category: 'Navigation', href: '/nodes', icon: Server },
		{ id: 'go-networks', title: 'Go to Networks', category: 'Navigation', href: '/networks', icon: Network },
		{ id: 'go-volumes', title: 'Go to Volumes', category: 'Navigation', href: '/volumes', icon: HardDrive },
		{ id: 'go-settings', title: 'Go to Settings', category: 'Navigation', href: '/settings', icon: Settings },
		{ id: 'go-alerts', title: 'Go to Alerts', category: 'Navigation', href: '/alerts', icon: Activity },
		{ id: 'create-vm', title: 'Create instance', category: 'Actions', href: '/vms', icon: Plus },
		{ id: 'create-network', title: 'Create Network', category: 'Actions', href: '/networks', icon: Plus }
	];

	const isOpen = $derived(getIsOpen());
	let query = $state('');
	let selectedIndex = $state(0);
	let inputRef = $state<HTMLInputElement | null>(null);
	let resultsRef = $state<HTMLDivElement | null>(null);

	let filtered = $derived(
		query.trim() === '' ? commands : commands.filter((c) =>
			c.title.toLowerCase().includes(query.toLowerCase()) || c.category.toLowerCase().includes(query.toLowerCase())
		)
	);

	function buildGroups(list: Command[]) {
		const map = new Map<string, Command[]>();
		for (const cmd of list) { const existing = map.get(cmd.category) ?? []; existing.push(cmd); map.set(cmd.category, existing); }
		return Array.from(map.entries());
	}
	let grouped = $derived(buildGroups(filtered));

	function getGlobalIndex(category: string, indexInGroup: number): number {
		let count = 0;
		for (const [cat, cmds] of grouped) { if (cat === category) return count + indexInGroup; count += cmds.length; }
		return 0;
	}

	function close() {
		closeCommandPalette();
		query = '';
		selectedIndex = 0;
	}
	function execute(cmd: Command) { close(); goto(cmd.href); }

	function handleKeyDown(event: KeyboardEvent) {
		if (!isOpen) return;
		const target = event.target as HTMLElement | null;
		if (target?.closest('button, a')) return;
		switch (event.key) {
			case 'ArrowDown': event.preventDefault(); if (filtered.length > 0) { selectedIndex = Math.min(selectedIndex + 1, filtered.length - 1); scrollToSelected(); } break;
			case 'ArrowUp': event.preventDefault(); if (filtered.length > 0) { selectedIndex = Math.max(selectedIndex - 1, 0); scrollToSelected(); } break;
			case 'Enter': { event.preventDefault(); if (filtered[selectedIndex]) execute(filtered[selectedIndex]); break; }
			case 'Home': event.preventDefault(); if (filtered.length > 0) { selectedIndex = 0; scrollToSelected(); } break;
			case 'End': event.preventDefault(); if (filtered.length > 0) { selectedIndex = filtered.length - 1; scrollToSelected(); } break;
		}
	}
	function scrollToSelected() {
		tick().then(() => { const el = resultsRef?.querySelector(`[data-index="${selectedIndex}"]`); if (el) el.scrollIntoView({ block: 'nearest', behavior: 'smooth' }); });
	}
	function handleInput(event: Event) { query = (event.target as HTMLInputElement).value; selectedIndex = 0; }

	$effect(() => {
		if (!isOpen) {
			query = '';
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
				<!-- Input -->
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
						aria-activedescendant={filtered.length > 0 ? `cmd-item-${selectedIndex}` : undefined}
					/>
					<kbd class="hidden sm:inline-flex items-center px-2 py-1 text-(length:--chv-text-xs) font-mono text-(--shell-text-muted) bg-(--shell-surface-muted) rounded-xs border border-(--border-subtle)">ESC</kbd>
				</div>
				<!-- Results -->
				<div bind:this={resultsRef} id="command-results" class="min-h-0 overflow-y-auto max-h-[50vh]" role="listbox" aria-label="Commands">
					{#if filtered.length === 0}
						<div class="px-4 py-8 text-center text-(--shell-text-muted)"><p class="text-(length:--chv-text-sm)">No commands found</p></div>
					{:else}
						{#each grouped as [category, cmds]}
							<div class="px-3 py-1.5 text-(length:--chv-text-xs) font-bold uppercase tracking-wider text-(--shell-text-muted) bg-(--shell-surface-muted)">{category}</div>
							{#each cmds as cmd, i}
								{@const globalIndex = getGlobalIndex(category, i)}
								{@const Icon = cmd.icon}
								<button
									type="button"
									id="cmd-item-{globalIndex}"
									data-index={globalIndex}
									role="option"
									aria-selected={selectedIndex === globalIndex}
									class="flex min-h-11 w-full items-center gap-3 px-4 py-2.5 text-left transition-colors duration-100"
									class:bg-[var(--shell-accent-soft)]={selectedIndex === globalIndex}
									onclick={() => execute(cmd)}
								>
									<Icon size={16} class="shrink-0 text-(--shell-text-muted)" aria-hidden="true" />
									<span class="flex-1 text-(length:--chv-text-sm) font-medium text-(--shell-text)">{cmd.title}</span>
								</button>
							{/each}
						{/each}
					{/if}
				</div>
				<!-- Footer -->
				<div class="flex shrink-0 items-center justify-between gap-3 border-t border-(--border-subtle) bg-(--shell-surface-muted) px-4 py-2 text-(length:--chv-text-xs) text-(--shell-text-muted)">
					<div class="flex items-center gap-3">
						<span class="flex items-center gap-1"><kbd class="px-1.5 py-0.5 bg-(--shell-surface) rounded-xs border border-(--border-subtle)">↑↓</kbd><span>Navigate</span></span>
						<span class="flex items-center gap-1"><kbd class="px-1.5 py-0.5 bg-(--shell-surface) rounded-xs border border-(--border-subtle)">↵</kbd><span>Select</span></span>
					</div>
					<div><span>{filtered.length} command{filtered.length !== 1 ? 's' : ''}</span></div>
				</div>
			</div>
		</div>
	</FocusTrap>
{/if}

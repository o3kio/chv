<script lang="ts">
	import type { PageDefinition } from '#lib/shell/app-shell.ts';
	import { ChevronLeft, ChevronRight, Search } from 'lucide-svelte';
	import UpdateStatus from './UpdateStatus.svelte';
	import { openCommandPalette } from '#lib/stores/commandPalette.svelte.ts';
	import { getCommandPaletteShortcutLabel } from '#lib/stores/keyboard.svelte.ts';

	interface Props {
		page: PageDefinition;
		navigationCollapsed: boolean;
		onToggleNavigation: () => void;
	}

	let { page, navigationCollapsed, onToggleNavigation }: Props = $props();
</script>

<div class="flex items-center justify-between gap-6 border border-(--content-border) rounded-sm bg-(--content-surface) px-4 py-2 min-h-[48px] max-[960px]:flex-col max-[960px]:items-stretch max-[960px]:gap-3">
	<div class="flex flex-col gap-0.5">
		<div class="text-(length:--chv-text-xs) font-bold tracking-[0.08em] uppercase text-(--shell-text-muted)">Control plane</div>
		<div class="text-(length:--chv-text-sm) font-bold text-(--shell-text)">{page.navLabel}</div>
	</div>

	<div class="flex min-w-0 flex-1 items-center justify-end gap-3 max-[960px]:w-full max-[960px]:flex-col max-[960px]:items-stretch">
		<button
			type="button"
			class="nav-toggle-button max-[960px]:hidden"
			aria-label={navigationCollapsed ? 'Expand navigation' : 'Collapse navigation'}
			title={navigationCollapsed ? 'Expand navigation' : 'Collapse navigation'}
			aria-expanded={!navigationCollapsed}
			onclick={onToggleNavigation}
		>
			{#if navigationCollapsed}<ChevronRight size={15} aria-hidden="true" />{:else}<ChevronLeft size={15} aria-hidden="true" />{/if}
		</button>
		<UpdateStatus />
		<button
			type="button"
			class="command-search-trigger flex items-center gap-2.5 min-h-[36px] border border-(--content-control-border) rounded-sm bg-(--content-surface-muted) px-3 w-[min(24rem,100%)] cursor-pointer transition-all duration-150 ease-in-out hover:border-(--content-control-border-hover) hover:bg-(--content-hover) focus-visible:outline-hidden focus-visible:border-(--content-focus) focus-visible:shadow-[0_0_0_3px_var(--color-primary-glow)] max-[960px]:w-full"
			style="font-family: inherit"
			onclick={openCommandPalette}
		>
			<span class="inline-flex shrink-0 text-(--shell-text-muted)" aria-hidden="true">
				<Search size={14} />
			</span>
			<span class="flex-1 border-0 bg-transparent p-0 text-(length:--chv-text-sm) font-medium text-(--shell-text-secondary) text-left">Search commands or jump to a resource</span>
			<kbd class="shrink-0 text-(length:--chv-text-xs) font-bold text-(--shell-text-muted) bg-(--content-surface) min-w-10 h-6 px-[0.45rem] grid place-items-center rounded-xs border border-(--content-border) font-mono">{getCommandPaletteShortcutLabel()}</kbd>
		</button>
	</div>
</div>

<style>
	.nav-toggle-button { display: inline-flex; width: 2rem; height: 2rem; flex: none; align-items: center; justify-content: center; border: 1px solid var(--content-control-border); border-radius: var(--radius-xs); background: var(--content-surface); color: var(--shell-text-secondary); cursor: pointer; }
	.nav-toggle-button:hover { background: var(--content-hover); color: var(--shell-text); }
	.nav-toggle-button:focus-visible { outline: 2px solid var(--content-focus); outline-offset: 2px; }
	@media (pointer: coarse) {
		.nav-toggle-button { width: var(--control-height-comfortable); height: var(--control-height-comfortable); }
		.command-search-trigger { min-height: var(--control-height-comfortable); }
	}
</style>

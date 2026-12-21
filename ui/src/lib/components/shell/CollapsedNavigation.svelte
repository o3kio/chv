<script lang="ts">
	import { Menu, X } from 'lucide-svelte';
	import { page } from '$app/state';
	import FocusTrap from '#lib/components/shared/FocusTrap.svelte';
	import SidebarNav from './SidebarNav.svelte';

	let open = $state(false);
	let trigger = $state<HTMLButtonElement | null>(null);
	let lastPathname = page.url.pathname;

	function close() {
		open = false;
		trigger?.focus();
	}

	$effect(() => {
		const pathname = page.url.pathname;
		if (pathname !== lastPathname) {
			open = false;
			lastPathname = pathname;
		}
	});
</script>

<div class="collapsed-nav-rail">
	<button bind:this={trigger} type="button" class="collapsed-nav-trigger" aria-label="Open navigation" aria-expanded={open} aria-controls={open ? 'collapsed-navigation-drawer' : undefined} onclick={() => (open = true)}>
		<Menu size={16} aria-hidden="true" />
	</button>
</div>

{#if open}
	<FocusTrap initialFocus=".navigation-drawer-close" onEscape={close}>
		<div class="fixed inset-0 z-50 flex">
			<!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
			<div class="absolute inset-0 bg-black/50" aria-hidden="true" onclick={close}></div>
			<div id="collapsed-navigation-drawer" class="navigation-drawer" role="dialog" aria-modal="true" aria-label="Primary navigation">
				<button type="button" class="navigation-drawer-close" aria-label="Close navigation" onclick={close}><X size={14} aria-hidden="true" /></button>
				<SidebarNav />
			</div>
		</div>
	</FocusTrap>
{/if}

<style>
	.collapsed-nav-rail { grid-column: 1; grid-row: 1; display: flex; justify-content: center; padding-top: 0.5rem; background: var(--sidebar-bg); border-right: 1px solid var(--sidebar-border); }
	.collapsed-nav-trigger { display: inline-flex; width: 2rem; height: 2rem; align-items: center; justify-content: center; border: 1px solid transparent; border-radius: var(--radius-xs); background: transparent; color: var(--sidebar-text); cursor: pointer; }
	.collapsed-nav-trigger:hover { background: var(--sidebar-hover); color: var(--sidebar-text-strong); }
	.collapsed-nav-trigger:focus-visible { outline: 2px solid var(--sidebar-focus); outline-offset: 2px; }
	.navigation-drawer { position: relative; z-index: 1; width: min(19rem, 90vw); height: 100%; padding: 2.75rem 0.75rem 0.75rem; border-right: 1px solid var(--sidebar-border); background: var(--sidebar-bg); color: var(--sidebar-text); box-shadow: var(--chv-shadow-lg); }
	.navigation-drawer-close { position: absolute; z-index: 2; top: 0.35rem; right: 0.45rem; display: inline-flex; min-width: 2rem; min-height: 2rem; align-items: center; justify-content: center; border: 1px solid var(--sidebar-control-border); border-radius: var(--radius-xs); background: var(--sidebar-surface); color: var(--sidebar-text); cursor: pointer; }
	.navigation-drawer-close:focus-visible { outline: 2px solid var(--sidebar-focus); outline-offset: 2px; }
	@media (pointer: coarse) {
		.collapsed-nav-trigger { width: var(--control-height-comfortable); height: var(--control-height-comfortable); }
		.navigation-drawer-close { min-width: var(--control-height-comfortable); min-height: var(--control-height-comfortable); }
	}
</style>

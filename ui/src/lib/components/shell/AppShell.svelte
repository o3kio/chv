<script lang="ts">
	import { onMount, type Snippet } from 'svelte';
	import { page } from '$app/state';
	import MobileNav from '#lib/components/shell/MobileNav.svelte';
	import SidebarNav from '#lib/components/shell/SidebarNav.svelte';
	import TopCommandBar from '#lib/components/shell/TopCommandBar.svelte';
	import InspectDrawer from '#lib/components/shell/InspectDrawer.svelte';
	import TaskTray from '#lib/components/shell/TaskTray.svelte';
	import FocusTrap from '#lib/components/shared/FocusTrap.svelte';
	import CollapsedNavigation from './CollapsedNavigation.svelte';
	import { selection } from '#lib/stores/selection.svelte.ts';
	import { getPageDefinition } from '#lib/shell/app-shell.ts';
	import { isLoggedIn } from '#lib/api/client.ts';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import { taskStream } from '#lib/stores/task-stream.svelte.ts';
	import { dashboard } from '#lib/stores/dashboard.svelte.ts';
	import { clampSidebarWidth, DEFAULT_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH } from '#lib/webui/shell-layout.ts';

	let { children }: { children?: Snippet } = $props();

	const currentPage = $derived(getPageDefinition(page.url.pathname));
	const showInspector = $derived(Boolean(selection.active.id));
	let inspectorOpen = $state(false);
	let isDesktop = $state(false);
	let isNavWide = $state(false);
	let sidebarWidth = $state(DEFAULT_SIDEBAR_WIDTH);
	let sidebarCollapsed = $state(false);
	let resizingSidebar = $state(false);
	let resizePointerId: number | null = null;
	let resizeStartX = 0;
	let resizeStartWidth = DEFAULT_SIDEBAR_WIDTH;
	const sidebarWidthStorageKey = 'chv.shell.sidebarWidth';
	const sidebarCollapsedStorageKey = 'chv.shell.sidebarCollapsed';
	const showCollapsedNav = $derived(isNavWide && sidebarCollapsed);

	// The shell owns the single inventory poll and task-stream subscription so
	// desktop/mobile nav variants can never start duplicate timers or streams.
	onMount(() => {
		try {
			const savedWidth = Number(localStorage.getItem(sidebarWidthStorageKey));
			if (Number.isFinite(savedWidth) && savedWidth > 0) sidebarWidth = clampSidebarWidth(savedWidth);
			sidebarCollapsed = localStorage.getItem(sidebarCollapsedStorageKey) === 'true';
		} catch {
			// Storage may be unavailable in private or restricted browsing modes.
		}
		// A client-side login can remount the shell without a full page reload;
		// clear stale auth-expiry gating before starting authorized acquisition.
		if (isLoggedIn()) {
			liveState.clearAuthExpired();
			taskStream.clearAuthExpired();
			dashboard.clearAuthExpired();
		}
		liveState.fetchInventory().catch(() => {});
		liveState.startInventoryPolling();
		void taskStream.connect(['vm', 'node', 'network', 'volume', 'image']);

		return () => {
			liveState.stopInventoryPolling();
			taskStream.disconnect();
			dashboard.stopPolling();
		};
	});

	function saveSidebarWidth() {
		try {
			localStorage.setItem(sidebarWidthStorageKey, String(sidebarWidth));
		} catch {
			// Resizing still works for this session when storage is unavailable.
		}
	}

	function toggleSidebar() {
		sidebarCollapsed = !sidebarCollapsed;
		try {
			localStorage.setItem(sidebarCollapsedStorageKey, String(sidebarCollapsed));
		} catch {
			// Collapsing remains available until navigation when storage is unavailable.
		}
	}

	function handleSidebarWidthInput(event: Event) {
		sidebarWidth = clampSidebarWidth(Number((event.currentTarget as HTMLInputElement).value));
		saveSidebarWidth();
	}

	function handleSidebarResizePointerDown(event: PointerEvent) {
		if (event.button !== 0 || event.isPrimary === false) return;
		// The native range control keeps keyboard resizing and the vertical
		// thumb affordance, but its pointer axis is vertical while the sidebar
		// resizes horizontally. Suppress the native range drag and track the
		// pointer horizontally from the divider instead.
		event.preventDefault();
		const target = event.currentTarget as HTMLInputElement;
		resizePointerId = event.pointerId;
		resizeStartX = event.clientX;
		resizeStartWidth = sidebarWidth;
		resizingSidebar = true;
		target.setPointerCapture?.(event.pointerId);
		target.focus({ preventScroll: true });
	}

	function handleSidebarResizePointerMove(event: PointerEvent) {
		if (!resizingSidebar || event.pointerId !== resizePointerId) return;
		event.preventDefault();
		sidebarWidth = clampSidebarWidth(resizeStartWidth + (event.clientX - resizeStartX));
	}

	function handleSidebarResizePointerEnd(event: PointerEvent) {
		if (event.pointerId !== resizePointerId) return;
		const target = event.currentTarget as HTMLInputElement;
		if (target.hasPointerCapture?.(event.pointerId)) {
			target.releasePointerCapture(event.pointerId);
		}
		resizePointerId = null;
		resizingSidebar = false;
		saveSidebarWidth();
	}

	$effect(() => {
		if (liveState.authExpired || taskStream.authExpired || dashboard.authExpired) {
			liveState.stopInventoryPolling();
			dashboard.markAuthExpired();
			if (!liveState.authExpired) {
				liveState.markAuthExpired();
			} else if (!taskStream.authExpired) {
				taskStream.markAuthExpired();
			}
		}
	});

	$effect(() => {
		if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
		const media = window.matchMedia('(min-width: 1280px)');
		isDesktop = media.matches;
		const onChange = (event: MediaQueryListEvent) => {
			isDesktop = event.matches;
		};
		media.addEventListener('change', onChange);
		return () => media.removeEventListener('change', onChange);
	});

	$effect(() => {
		if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
		const media = window.matchMedia('(min-width: 961px)');
		isNavWide = media.matches;
		const onChange = (event: MediaQueryListEvent) => {
			isNavWide = event.matches;
		};
		media.addEventListener('change', onChange);
		return () => media.removeEventListener('change', onChange);
	});

	$effect(() => {
		if (!showInspector || isDesktop) inspectorOpen = false;
	});

	const documentTitle = $derived.by(() => {
		const pathname = page.url.pathname;
		if (pathname.startsWith('/architectures') || pathname.startsWith('/backup-jobs')) {
			return null;
		}
		if (pathname.startsWith('/vms/')) return 'Instance details · CellHV';
		if (pathname.startsWith('/nodes/')) return 'Host details · CellHV';
		if (pathname.startsWith('/tasks/')) return 'Task details · CellHV';
		return `${currentPage.title} · CellHV`;
	});
</script>

<svelte:head>
	{#if documentTitle}
		<title>{documentTitle}</title>
	{/if}
</svelte:head>

<a class="absolute -top-16 left-4 z-20 px-[0.9rem] py-[0.65rem] rounded-xl bg-(--action-primary-bg) text-(--action-primary-text) no-underline focus:top-4 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-(--content-focus)" href="#shell-main">Skip to content</a>

<div class="shell-layout grid bg-(--shell-bg) text-(--shell-text) dot-grid" class:shell-layout--nav-collapsed={showCollapsedNav} style="--shell-sidebar-width: {sidebarWidth}px">
	<div class="shell-mobile-nav shell-sidebar hidden max-[960px]:block">
		<MobileNav nodes={liveState.nodes} />
	</div>

	{#if showCollapsedNav}
		<CollapsedNavigation />
	{:else}
		<aside class="shell-sidebar sticky top-0 h-full min-h-0 p-3 border-r border-(--sidebar-border) bg-(--sidebar-bg) text-(--sidebar-text) z-10 max-[960px]:hidden">
			<SidebarNav />
		</aside>
		<input
			type="range"
			class="sidebar-resize max-[960px]:hidden"
			class:sidebar-resizing={resizingSidebar}
			aria-orientation="vertical"
			aria-label="Resize navigation"
			aria-valuemin={MIN_SIDEBAR_WIDTH}
			aria-valuemax={MAX_SIDEBAR_WIDTH}
			aria-valuenow={sidebarWidth}
			aria-valuetext={sidebarWidth + ' pixels'}
			aria-describedby="sidebar-resize-help"
			aria-keyshortcuts="ArrowUp ArrowDown PageUp PageDown Home End"
			min={MIN_SIDEBAR_WIDTH}
			max={MAX_SIDEBAR_WIDTH}
			step="8"
			value={sidebarWidth}
			oninput={handleSidebarWidthInput}
			onpointerdown={handleSidebarResizePointerDown}
			onpointermove={handleSidebarResizePointerMove}
			onpointerup={handleSidebarResizePointerEnd}
			onpointercancel={handleSidebarResizePointerEnd}
			onlostpointercapture={handleSidebarResizePointerEnd}
			data-testid="sidebar-resize"
		/>
		<span id="sidebar-resize-help" class="sr-only">Drag the divider left or right to resize navigation. Use the arrow keys to resize. Page Up and Page Down move farther. Home and End set the minimum and maximum widths.</span>
	{/if}

	<div class="shell-column min-w-0 max-[960px]:pt-[56px]">
		<TopCommandBar page={currentPage} navigationCollapsed={sidebarCollapsed} onToggleNavigation={toggleSidebar} />
		{#if showInspector}
			<div class="hidden max-[1280px]:flex items-center justify-between gap-3 border-b border-(--shell-line) bg-(--shell-surface) px-5 py-2 max-[960px]:px-3.5">
				<span class="min-w-0 truncate text-(length:--chv-text-sm) text-(--shell-text-secondary)">
					Inspecting <strong class="text-(--shell-text)">{selection.active.label ?? selection.active.id}</strong>
				</span>
				<button
					type="button"
					class="min-h-10 shrink-0 rounded-sm border border-(--content-control-border) bg-(--content-surface-muted) px-3 text-(length:--chv-text-sm) font-medium text-(--shell-text) hover:border-primary focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
					aria-expanded={inspectorOpen}
					aria-controls="mobile-inspector"
					onclick={() => (inspectorOpen = true)}
				>
					Open inspector
				</button>
			</div>
		{/if}
		<div class="shell-workspace grid min-h-0 {showInspector ? 'max-[1280px]:grid-cols-1!' : ''}" style="grid-template-columns: {showInspector ? 'minmax(0, 1fr) minmax(18rem, var(--inspector-width, 320px))' : 'minmax(0, 1fr)'};">
			<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
			<main id="shell-main" tabindex="-1" class="min-w-0 min-h-0 px-4 py-3 overflow-y-auto max-[960px]:px-3 max-[960px]:py-2.5 focus:outline-hidden">
				{@render children?.()}
			</main>
			{#if showInspector && isDesktop}
				<aside class="border-l border-(--shell-line) bg-(--shell-surface) min-w-0 overflow-y-auto">
					<InspectDrawer />
				</aside>
			{/if}
		</div>
		<TaskTray />
	</div>
</div>

<style>
	#shell-main :global(a),
	#shell-main :global(button),
	#shell-main :global(input),
	#shell-main :global(select),
	#shell-main :global([tabindex]) {
		scroll-margin-bottom: 1rem;
	}

	.shell-layout { grid-template-columns: var(--shell-sidebar-width) 4px minmax(0, 1fr); grid-template-rows: minmax(0, 1fr); height: 100vh; height: 100dvh; overflow: hidden; }
	.shell-layout > .shell-mobile-nav { grid-column: 1; grid-row: 1; }
	.shell-layout > aside.shell-sidebar { grid-column: 1; grid-row: 1; }
	.shell-layout > .sidebar-resize { grid-column: 2; grid-row: 1; }
	.shell-column { display: flex; grid-column: 3; grid-row: 1; flex-direction: column; min-width: 0; min-height: 0; height: 100%; overflow: hidden; }
	.shell-workspace { display: grid; flex: 1 1 auto; min-height: 0; }
	.sidebar-resize { position: relative; z-index: 11; width: 24px; min-width: 0; height: 100%; margin-inline: -10px; padding: 0; border: 0; appearance: none; writing-mode: vertical-lr; direction: rtl; background: transparent; cursor: col-resize; touch-action: none; user-select: none; }
	.sidebar-resize::-webkit-slider-runnable-track { width: 1px; background: var(--sidebar-border); }
	.sidebar-resize::-webkit-slider-thumb { width: 8px; height: 32px; appearance: none; border: 1px solid var(--sidebar-border); border-radius: 999px; background: var(--sidebar-surface); box-shadow: var(--chv-shadow-sm); }
	.sidebar-resize::-moz-range-track { width: 1px; background: var(--sidebar-border); }
	.sidebar-resize::-moz-range-thumb { width: 8px; height: 32px; border: 1px solid var(--sidebar-border); border-radius: 999px; background: var(--sidebar-surface); box-shadow: var(--chv-shadow-sm); }
	.sidebar-resize:focus-visible { outline: 2px solid var(--sidebar-focus); outline-offset: 2px; }
	.shell-layout--nav-collapsed { grid-template-columns: 56px 0 minmax(0, 1fr); }
	@media (max-width: 960px) {
		.shell-layout, .shell-layout--nav-collapsed { grid-template-columns: minmax(0, 1fr); grid-template-rows: auto minmax(0, 1fr); }
		.shell-layout > .shell-mobile-nav { grid-column: 1; grid-row: 1; }
		.shell-column { grid-column: 1; grid-row: 2; }
	}
</style>

{#if showInspector && inspectorOpen && !isDesktop}
	<FocusTrap onEscape={() => (inspectorOpen = false)}>
		<div class="fixed inset-0 z-50 flex justify-end">
			<!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
			<div class="absolute inset-0 bg-black/50" aria-hidden="true" onclick={() => (inspectorOpen = false)}></div>
			<div
				id="mobile-inspector"
				role="dialog"
				aria-modal="true"
				aria-label="Quick inspector"
				class="relative h-full w-[min(22rem,100vw)] border-l border-(--shell-line) bg-(--shell-surface) shadow-xl"
			>
				<InspectDrawer onClose={() => (inspectorOpen = false)} />
			</div>
		</div>
	</FocusTrap>
{/if}

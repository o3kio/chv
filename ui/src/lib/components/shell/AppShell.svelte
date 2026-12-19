<script lang="ts">
	import { onMount, type Snippet } from 'svelte';
	import { page } from '$app/state';
	import MobileNav from '#lib/components/shell/MobileNav.svelte';
	import SidebarNav from '#lib/components/shell/SidebarNav.svelte';
	import TopCommandBar from '#lib/components/shell/TopCommandBar.svelte';
	import InspectDrawer from '#lib/components/shell/InspectDrawer.svelte';
	import TaskTray from '#lib/components/shell/TaskTray.svelte';
	import FocusTrap from '#lib/components/shared/FocusTrap.svelte';
	import { selection } from '#lib/stores/selection.svelte.ts';
	import { getPageDefinition } from '#lib/shell/app-shell.ts';
	import { isLoggedIn } from '#lib/api/client.ts';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import { taskStream } from '#lib/stores/task-stream.svelte.ts';
	import { dashboard } from '#lib/stores/dashboard.svelte.ts';

	let { children }: { children?: Snippet } = $props();

	const currentPage = $derived(getPageDefinition(page.url.pathname));
	const showInspector = $derived(Boolean(selection.active.id));
	let inspectorOpen = $state(false);
	let isDesktop = $state(false);

	// The shell owns the single inventory poll and task-stream subscription so
	// desktop/mobile nav variants can never start duplicate timers or streams.
	onMount(() => {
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

<div class="grid min-h-screen bg-(--shell-bg) text-(--shell-text) dot-grid max-[960px]:grid-cols-1!" style="grid-template-columns: var(--sidebar-width) 1fr;">
	<div class="shell-sidebar hidden max-[960px]:block">
		<MobileNav nodes={liveState.nodes} />
	</div>

	<aside class="shell-sidebar sticky top-0 h-screen p-4 border-r border-(--sidebar-border) bg-(--sidebar-bg) text-(--sidebar-text) z-10 max-[960px]:hidden">
		<SidebarNav />
	</aside>

	<div class="flex flex-col min-w-0 max-[960px]:pt-[56px]">
		<TopCommandBar page={currentPage} />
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
		<div class="flex-1 grid min-h-0 {showInspector ? 'max-[1280px]:grid-cols-1!' : ''}" style="grid-template-columns: {showInspector ? 'minmax(0, 1fr) minmax(18rem, var(--inspector-width, 320px))' : 'minmax(0, 1fr)'};">
			<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
			<main id="shell-main" tabindex="-1" class="min-w-0 px-5 py-4 pb-24 overflow-y-auto max-[960px]:px-3.5 max-[960px]:py-3.5 max-[960px]:pb-24 focus:outline-hidden">
				{@render children?.()}
			</main>
			{#if showInspector && isDesktop}
				<aside class="border-l border-(--shell-line) bg-(--shell-surface) min-w-0 overflow-y-auto">
					<InspectDrawer />
				</aside>
			{/if}
		</div>
	</div>
</div>

<style>
	#shell-main :global(a),
	#shell-main :global(button),
	#shell-main :global(input),
	#shell-main :global(select),
	#shell-main :global([tabindex]) {
		scroll-margin-bottom: 5rem;
	}
</style>

<TaskTray />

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

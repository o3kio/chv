<script lang="ts">
	import type { Snippet } from 'svelte';
	import { isLoggedIn } from '#lib/api/client.ts';
	import CommandPalette from '#lib/components/shell/CommandPalette.svelte';
	import KeyboardShortcutsHelp from '#lib/components/shared/KeyboardShortcutsHelp.svelte';
	import QuickActions from '#lib/components/shared/QuickActions.svelte';
	import AppShell from '#lib/components/shell/AppShell.svelte';
	import ToastContainer from '#lib/components/primitives/ToastContainer.svelte';
	import {
		createGlobalShortcuts,
		initKeyboardShortcuts,
		registerShortcuts,
		setActiveContext
	} from '#lib/stores/keyboard.svelte.ts';
	import { openCommandPalette } from '#lib/stores/commandPalette.svelte.ts';
	import {
		buildSearchIndex,
		loadRecentSearches,
		setSearchCoverage
	} from '#lib/stores/search.svelte.ts';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import { activeRouteCacheKey } from '#lib/webui/route-cache-key.ts';
	import { clearSessionScopedState } from '#lib/shell/session-scope.ts';
	import { theme } from '#lib/stores/theme.svelte.ts';
	import { goto } from '$app/navigation';
	import { browser } from '$app/env';
	import { page } from '$app/state';
	import { onMount, untrack } from 'svelte';
	import '../app.css';

	let { children }: { children?: Snippet } = $props();
	const publicPaths = ['/login', '/install', '/change-password'];
	let quickActionsOpen = $state(false);

	const isPublicRoute = $derived(
		publicPaths.some((publicPath) => page.url.pathname.startsWith(publicPath))
	);

	function getContextFromPath(pathname: string): string {
		if (pathname === '/vms') return 'vms';
		if (pathname.startsWith('/vms/')) return 'vm-detail';
		return 'global';
	}

	$effect(() => {
		const pathname = page.url.pathname;
		const search = page.url.search;
		setActiveContext(getContextFromPath(pathname));
		const key = activeRouteCacheKey(pathname, new URLSearchParams(search));
		untrack(() => liveState.setActiveRouteKey(key, pathname));
	});

	// Keep the unified search index in sync with the already authorized
	// inventory loaded by the shell. No additional search fetches are issued.
	$effect(() => {
		const nodes = liveState.nodes;
		const vms = liveState.vms;
		const inventoryLoading = liveState.inventoryLoading;
		const inventoryLoaded = liveState.inventoryLoaded;
		const inventoryError = liveState.inventoryError;
		const coverage = {
			inventoryLoading,
			inventoryLoaded,
			inventoryError,
			hostsCount: nodes.length,
			instancesCount: vms.length
		};
		// The search store owns reactive index/coverage state; untrack those
		// writes so this effect depends only on the inventory inputs above.
		untrack(() => {
			buildSearchIndex({ nodes, vms, includeActions: true });
			setSearchCoverage(coverage);
		});
	});

	// Public routes do not expose the palette or retain account-scoped shell,
	// search, selection, inventory, or cache state from a previous session.
	$effect(() => {
		if (!browser || !isPublicRoute) return;
		// Session cleanup resets search/palette stores; keep those writes from
		// becoming dependencies of this route-scoped effect.
		untrack(() => {
			void clearSessionScopedState();
		});
	});

	onMount(() => {
		theme.init();

		if (!isPublicRoute && !isLoggedIn()) {
			goto('/login');
		}

		loadRecentSearches();

		const cleanupKeyboard = initKeyboardShortcuts();
		const unregisterGlobals = registerShortcuts(
			createGlobalShortcuts(
				() => {
					if (!isPublicRoute) quickActionsOpen = true;
				},
				() => {
					if (!isPublicRoute) openCommandPalette();
				}
			)
		);

		return () => {
			cleanupKeyboard?.();
			unregisterGlobals();
		};
	});
</script>

<ToastContainer />
<KeyboardShortcutsHelp />
<QuickActions bind:open={quickActionsOpen} />
{#if !isPublicRoute}
	<CommandPalette />
{/if}

{#if isPublicRoute}
	{@render children?.()}
{:else}
	<AppShell>
		{@render children?.()}
	</AppShell>
{/if}

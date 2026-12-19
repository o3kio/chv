<script lang="ts">
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { fade } from 'svelte/transition';
	import {
		BellRing,
		Database,
		LayoutGrid,
		Image as ImageIcon,
		HardDrive,
		Network,
		Settings,
		X
	} from 'lucide-svelte';
	import { clearToken } from '#lib/api/client.ts';
	import { clearSessionScopedState } from '#lib/shell/session-scope.ts';
	import FocusTrap from '#lib/components/shared/FocusTrap.svelte';
	import MobileNavHeader from '#lib/components/shell/MobileNavHeader.svelte';
	import MobileNavList from '#lib/components/shell/MobileNavList.svelte';
	import MobileNavFooter from '#lib/components/shell/MobileNavFooter.svelte';
	import type { NodeWithResources } from '#lib/api/types.ts';

	interface Props {
		nodes?: NodeWithResources[];
		userName?: string;
		userEmail?: string;
	}

	let {
		nodes = [],
		userName = 'Administrator',
		userEmail = 'admin@chv.local'
	}: Props = $props();

	let isOpen = $state(false);

	$effect(() => {
		if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
		const media = window.matchMedia('(min-width: 960px)');
		if (media.matches) isOpen = false;
		const onChange = (event: MediaQueryListEvent) => {
			if (event.matches) isOpen = false;
		};
		media.addEventListener('change', onChange);
		return () => media.removeEventListener('change', onChange);
	});

	let currentPath = $derived(page.url.pathname);

	const navItems = [
		{ id: 'overview', label: 'Overview', icon: LayoutGrid, href: '/' },
		{ id: 'global-images', label: 'Images', icon: ImageIcon, href: '/images' },
		{ id: 'global-networks', label: 'Networks', icon: Network, href: '/networks' },
		{ id: 'global-storage', label: 'Volumes', icon: HardDrive, href: '/volumes' },
		{ id: 'global-alerts', label: 'Alerts', icon: BellRing, href: '/alerts' },
		{ id: 'settings', label: 'Settings', icon: Settings, href: '/settings' }
	];

	function toggleMenu() {
		isOpen = !isOpen;
	}

	function closeMenu() {
		isOpen = false;
	}

	function handleNavClick(_href: string) {
		closeMenu();
	}

	function isActive(href: string): boolean {
		if (href === '/') return currentPath === '/';
		return currentPath.startsWith(href);
	}

	async function handleLogout() {
		try {
			const { createAPIClient } = await import('#lib/api/client.ts');
			await createAPIClient().logout();
		} catch {
			// Best-effort: clear the client hints regardless.
		}
		clearToken();
		await clearSessionScopedState();
		goto('/login');
		closeMenu();
	}
</script>

<!-- Mobile Header -->
<MobileNavHeader {isOpen} {toggleMenu} />

<FocusTrap active={isOpen} onEscape={closeMenu} initialFocus="#mobile-nav-menu a[href]">
	{#if isOpen}
		<!-- Backdrop -->
		<!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
		<div
			class="menu-backdrop"
			transition:fade={{ duration: 200 }}
			onclick={closeMenu}
			aria-hidden="true"
		></div>
	{/if}

	<!-- Menu Panel -->
	<div
		id="mobile-nav-menu"
		class="menu-panel"
		role="dialog"
		aria-modal="true"
		aria-label="Navigation menu"
		hidden={!isOpen}
	>
		<div class="menu-header">
			<div class="logo">
				<div class="logo-icon">
					<Database size={20} aria-hidden="true" />
				</div>
				<div>
					<div class="logo-text">CHV</div>
					<div class="logo-subtitle">Control plane</div>
				</div>
			</div>
			<button
				type="button"
				class="menu-close"
				onclick={closeMenu}
				aria-label="Close navigation menu"
			>
				<X size={20} aria-hidden="true" />
			</button>
		</div>

		<nav class="menu-nav" aria-label="Mobile navigation">
			<MobileNavList {navItems} {nodes} {isActive} {handleNavClick} />

			<!-- User Section -->
			<MobileNavFooter {userName} {userEmail} {handleLogout} />
		</nav>
	</div>
</FocusTrap>

<style>
	.menu-backdrop {
		position: fixed;
		inset: 0;
		background: rgba(0, 0, 0, 0.5);
		z-index: 55;
	}

	.menu-panel {
		position: fixed;
		top: 0;
		left: 0;
		bottom: 0;
		width: 280px;
		max-width: 85vw;
		background: var(--sidebar-bg);
		z-index: 56;
		display: flex;
		flex-direction: column;
		border-right: 1px solid var(--sidebar-border);
	}

	.menu-nav {
		display: flex;
		flex-direction: column;
		flex: 1;
		min-height: 0;
	}

	.menu-close {
		display: grid;
		place-items: center;
		width: 44px;
		height: 44px;
		border: none;
		border-radius: 8px;
		background: transparent;
		color: var(--sidebar-text-muted);
		cursor: pointer;
	}

	.menu-close:hover {
		background: var(--sidebar-hover);
		color: var(--sidebar-text-strong);
	}

	.menu-close:focus-visible {
		outline: 2px solid var(--sidebar-focus);
		outline-offset: -2px;
	}

	.menu-panel[hidden] {
		display: none;
	}

	.menu-header {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
		padding: 0.75rem 0.75rem 0.75rem 1rem;
		border-bottom: 1px solid var(--sidebar-border);
		background: var(--sidebar-surface);
	}

	.logo {
		display: flex;
		align-items: center;
		gap: 0.75rem;
	}

	.logo-icon {
		width: 32px;
		height: 32px;
		border-radius: 8px;
		background: var(--action-primary-bg);
		display: flex;
		align-items: center;
		justify-content: center;
		color: var(--action-primary-text);
	}

	.logo-text {
		font-size: 1.125rem;
		font-weight: 600;
		color: var(--sidebar-text-strong);
	}

	.logo-subtitle {
		font-size: 0.625rem;
		color: var(--sidebar-text-muted);
	}
</style>

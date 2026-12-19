<script lang="ts">
	import { page } from '$app/state';
	import {
		Image,
		Network,
		HardDrive,
		Activity,
		AlertCircle,
		BellRing,
		Settings
	} from 'lucide-svelte';

	function isActive(href: string, pathname: string): boolean {
		if (href === '/') return pathname === '/';
		return pathname === href || pathname.startsWith(`${href}/`);
	}

	const links = [
		{ href: '/images', icon: Image, label: 'Images' },
		{ href: '/networks', icon: Network, label: 'Networks' },
		{ href: '/volumes', icon: HardDrive, label: 'Storage Pools' },
		{ href: '/tasks', icon: Activity, label: 'Tasks' },
		{ href: '/events', icon: AlertCircle, label: 'Events' },
		{ href: '/alerts', icon: BellRing, label: 'Alerts' },
		{ href: '/settings', icon: Settings, label: 'Settings' }
	];
</script>

<div class="flex flex-col gap-1">
	<div class="sidebar-section-label">Global</div>

	{#each links as link}
		<a
			href={link.href}
			class="sidebar-nav-link"
			aria-current={isActive(link.href, page.url.pathname) ? 'page' : undefined}
		>
			<link.icon size={14} />
			<span>{link.label}</span>
		</a>
	{/each}
</div>

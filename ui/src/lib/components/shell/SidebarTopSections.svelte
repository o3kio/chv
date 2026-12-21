<script lang="ts">
	import { page } from '$app/state';
	import { ChevronDown, Compass, House, LayoutGrid } from 'lucide-svelte';

	interface Props {
		openGroups: Record<string, boolean>;
		onToggleGroup: (key: string) => void;
	}

	let { openGroups, onToggleGroup }: Props = $props();

	function isActive(href: string, pathname: string): boolean {
		if (href === '/') return pathname === '/';
		return pathname === href || pathname.startsWith(`${href}/`);
	}

	const savedTopologiesActive = $derived(
		page.url.pathname === '/architectures' ||
			(page.url.pathname.startsWith('/architectures/') &&
				!page.url.pathname.startsWith('/architectures/new'))
	);
</script>

<!-- DESIGN group (Architecture Designer) — placed above Overview per ADR-037 -->
<div class="flex flex-col gap-1" data-testid="nav-design-group">
	<button
		type="button"
		class="sidebar-group-toggle flex min-h-6 items-center gap-2 text-[10px] font-bold uppercase tracking-wider text-(--sidebar-text-muted) bg-transparent border-none cursor-pointer rounded-xs px-2 py-1 hover:bg-(--sidebar-hover) hover:text-(--sidebar-text-strong)"
		aria-expanded={openGroups['design']}
		aria-controls="group-design"
		onclick={() => onToggleGroup('design')}
	>
		<ChevronDown size={10} class={!openGroups['design'] ? '-rotate-90' : ''} aria-hidden="true" />
		<span>Design</span>
	</button>

	{#if openGroups['design']}
		<div id="group-design" class="flex flex-col gap-1">
			<a
				href="/architectures/new"
				data-testid="nav-architecture-designer"
				class="sidebar-nav-link"
				aria-current={isActive('/architectures/new', page.url.pathname) ? 'page' : undefined}
			>
				<Compass size={14} />
				<span>Architecture Designer</span>
			</a>
			<a
				href="/architectures"
				data-testid="nav-saved-topologies"
				class="sidebar-nav-link"
				aria-current={savedTopologiesActive ? 'page' : undefined}
			>
				<LayoutGrid size={14} />
				<span>Architectures</span>
			</a>
		</div>
	{/if}
</div>

<!-- Overview -->
<div class="flex flex-col gap-1">
	<a
		href="/"
		class="sidebar-nav-link"
		aria-current={isActive('/', page.url.pathname) ? 'page' : undefined}
	>
		<House size={14} />
		<span>Overview</span>
	</a>
</div>

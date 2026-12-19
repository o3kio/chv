<script lang="ts">
	import { onMount } from 'svelte';
	import { Server } from 'lucide-svelte';
	import type { ComponentType } from 'svelte';
	import type { NodeWithResources } from '#lib/api/types.ts';
	import { nodeStatusFromResource } from '#lib/webui/node-state.ts';

	interface NavItem {
		id: string;
		label: string;
		icon: ComponentType;
		href: string;
	}

	interface Props {
		navItems: NavItem[];
		nodes: NodeWithResources[];
		isActive: (href: string) => boolean;
		handleNavClick: (href: string) => void;
	}

	let { navItems, nodes, isActive, handleNavClick }: Props = $props();

	let nowMs = $state(Date.now());
	onMount(() => {
		const timer = setInterval(() => {
			nowMs = Date.now();
		}, 1000);
		return () => clearInterval(timer);
	});

	const nodeItems = $derived(
		nodes.map((node) => ({
			node,
			status: nodeStatusFromResource(node, nowMs)
		}))
	);
</script>

<div class="menu-content">
	<!-- Main Navigation -->
	<ul class="nav-list">
		{#each navItems as item}
			<li>
				<a
					href={item.href}
					class="nav-item"
					class:active={isActive(item.href)}
					aria-current={isActive(item.href) ? 'page' : undefined}
					onclick={() => handleNavClick(item.href)}
				>
					<item.icon size={20} aria-hidden="true" />
					<span>{item.label}</span>
				</a>
			</li>
		{/each}
	</ul>

	<!-- Hosts section -->
	{#if nodeItems.length > 0}
		<hr class="section-divider" />

		<h2 class="section-title">Hosts</h2>

		<ul class="nav-list">
			{#each nodeItems as { node, status }}
				<li>
					<a
						href={`/nodes/${node.id}`}
						class="nav-item"
						class:active={isActive(`/nodes/${node.id}`)}
						aria-current={isActive(`/nodes/${node.id}`) ? 'page' : undefined}
						onclick={() => handleNavClick(`/nodes/${node.id}`)}
					>
						<Server size={20} aria-hidden="true" />
						<span>{node.name}</span>
						<span
							class="status-indicator"
							class:online={status === 'online'}
							data-status={status}
							aria-hidden="true"
						></span>
						<span class="sr-only">
							{status === 'online'
								? 'Online'
								: status === 'unknown' || !status
									? 'Unknown'
									: status === 'maintenance'
										? 'Maintenance'
										: status === 'error'
											? 'Error'
											: 'Offline'}
						</span>
					</a>
				</li>
			{/each}
		</ul>
	{/if}
</div>

<style>
	.menu-content {
		flex: 1;
		overflow-y: auto;
		padding: 0.5rem 0;
	}

	.nav-list {
		list-style: none;
		margin: 0;
		padding: 0;
	}

	.nav-item {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		min-height: 44px;
		padding: 0.75rem 1rem;
		color: var(--sidebar-text);
		text-decoration: none;
		font-size: 0.875rem;
		transition: all 0.15s ease;
		position: relative;
	}

	.nav-item:hover {
		background: var(--sidebar-hover);
		color: var(--sidebar-text-strong);
	}

	.nav-item.active {
		background: var(--sidebar-selected-bg);
		color: var(--sidebar-selected-text);
		font-weight: 600;
	}

	.nav-item.active::before {
		content: '';
		position: absolute;
		left: 0;
		top: 50%;
		transform: translateY(-50%);
		width: 3px;
		height: 20px;
		background: var(--sidebar-selected-indicator);
		border-radius: 0 2px 2px 0;
	}

	.nav-item:focus-visible {
		outline: 2px solid var(--sidebar-focus);
		outline-offset: -2px;
	}

	.section-divider {
		border: 0;
		height: 1px;
		background: var(--sidebar-border);
		margin: 0.5rem 1rem;
	}

	.section-title {
		margin: 0;
		padding: 0.5rem 1rem;
		font-size: 0.625rem;
		font-weight: 600;
		text-transform: uppercase;
		letter-spacing: 0.1em;
		color: var(--sidebar-text-muted);
	}

	.status-indicator {
		width: 6px;
		height: 6px;
		border-radius: 50%;
		background: var(--sidebar-status-offline);
		margin-left: auto;
	}

	.status-indicator.online {
		background: var(--sidebar-status-online);
	}
</style>

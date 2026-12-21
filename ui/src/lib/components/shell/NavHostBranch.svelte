<script lang="ts">
	import { page } from '$app/state';
	import { onMount } from 'svelte';
	import { ChevronDown } from 'lucide-svelte';
	import { selection } from '#lib/stores/selection.svelte.ts';
	import NavInstanceRow from './NavInstanceRow.svelte';
	import type { InstanceTreeItem, NodeWithResources } from '#lib/api/types.ts';
	import { nodeStatusFromResource } from '#lib/webui/node-state.ts';

	interface Props {
		host: NodeWithResources;
		vms: InstanceTreeItem[];
		expanded: boolean;
		toggleKey: string;
		openMenuVmId: string | null;
		onToggle: (key: string) => void;
		onSelectVm: (vmId: string, vmName: string) => void;
		onContextMenu: (event: MouseEvent, instance: InstanceTreeItem) => void;
		onKebabClick: (event: MouseEvent, instance: InstanceTreeItem) => void;
	}

	let {
		host,
		vms,
		expanded,
		toggleKey,
		openMenuVmId,
		onToggle,
		onSelectVm,
		onContextMenu,
		onKebabClick
	}: Props = $props();

	const active = $derived(
		page.url.pathname === `/nodes/${host.id}` ||
			page.url.pathname.startsWith(`/nodes/${host.id}/`)
	);
	const groupId = $derived(`group-host-${host.id}`);
	let nowMs = $state(Date.now());
	onMount(() => {
		const timer = setInterval(() => {
			nowMs = Date.now();
		}, 1000);
		return () => clearInterval(timer);
	});
	const hostStatus = $derived(nodeStatusFromResource(host, nowMs));
</script>

<div class="flex flex-col" data-testid="nav-host-branch" data-host-id={host.id}>
	<div class="app-nav__host-row">
		<button
			type="button"
			class="app-nav__host-toggle"
			aria-label="{expanded ? 'Collapse' : 'Expand'} host {host.name}"
			aria-expanded={expanded}
			aria-controls={groupId}
			onclick={() => onToggle(toggleKey)}
		>
			<ChevronDown size={10} class={!expanded ? '-rotate-90' : ''} aria-hidden="true" />
		</button>
		<a
			href="/nodes/{host.id}"
			class="app-nav__host-link {active ? 'app-nav__host-link--active' : ''}"
			aria-current={active ? 'page' : undefined}
			data-testid="nav-host-link"
			onclick={() => selection.select('node', host.id, host.name)}
		>
			<span
				class="app-nav__host-dot {hostStatus === 'online'
					? 'app-nav__host-dot--online'
					: hostStatus === 'error'
						? 'app-nav__host-dot--error'
						: ''}"
				data-status={hostStatus}
				aria-hidden="true"
			></span>
			<span class="truncate">{host.name}</span>
		</a>
	</div>

	{#if expanded}
		<div id={groupId} class="app-nav__instance-list" data-testid="nav-host-children">
			{#if vms.length === 0}
				<div class="py-1 px-2 text-[10px] text-(--sidebar-text-muted)">No instances.</div>
			{:else}
				{#each vms as vm (vm.id)}
					<NavInstanceRow
						instance={vm}
						menuOpen={openMenuVmId === vm.id}
						onSelect={onSelectVm}
						{onContextMenu}
						{onKebabClick}
					/>
				{/each}
			{/if}
		</div>
	{/if}
</div>

<style>
	.app-nav__host-row {
		display: grid;
		grid-template-columns: 1.5rem minmax(0, 1fr);
		align-items: center;
		gap: 0.15rem;
	}

	.app-nav__host-toggle {
		display: grid;
		place-items: center;
		width: 1.5rem;
		height: 1.625rem;
		padding: 0;
		border: 0;
		border-radius: var(--radius-xs);
		background: transparent;
		color: var(--sidebar-text);
		cursor: pointer;
	}

	.app-nav__host-toggle:hover {
		background: var(--sidebar-hover);
		color: var(--sidebar-text-strong);
	}

	.app-nav__host-link {
		display: grid;
		grid-template-columns: 0.4rem minmax(0, 1fr);
		align-items: center;
		gap: 0.35rem;
		min-height: 1.625rem;
		padding: 0.25rem 0.45rem;
		border-radius: var(--radius-xs);
		color: var(--sidebar-text);
		font-size: var(--chv-text-sm);
		text-decoration: none;
		transition:
			background-color 120ms ease-in-out,
			color 120ms ease-in-out;
	}

	.app-nav__host-link:hover,
	.app-nav__host-link:focus-visible,
	.app-nav__host-toggle:focus-visible {
		background: var(--sidebar-hover);
		color: var(--sidebar-text-strong);
	}

	.app-nav__host-toggle:focus-visible,
	.app-nav__host-link:focus-visible {
		outline: 2px solid var(--sidebar-focus);
		outline-offset: 1px;
	}

	.app-nav__host-dot {
		width: 0.375rem;
		height: 0.375rem;
		border-radius: 9999px;
		background: var(--sidebar-status-offline);
	}

	.app-nav__host-dot--online {
		background: var(--sidebar-status-online);
	}

	.app-nav__host-dot--error {
		background: var(--sidebar-status-error);
	}

	.app-nav__host-link--active {
		background: var(--sidebar-selected-bg) !important;
		color: var(--sidebar-selected-text) !important;
		box-shadow: inset 2px 0 0 var(--sidebar-selected-indicator);
		font-weight: 600;
	}

	.app-nav__instance-list {
		display: flex;
		flex-direction: column;
		gap: 0.125rem;
		margin-left: 0.55rem;
		padding-left: 0.45rem;
		border-left: 1px solid var(--sidebar-border);
	}

	@media (pointer: coarse) {
		.app-nav__host-row {
			grid-template-columns: var(--control-height-comfortable) minmax(0, 1fr);
		}
		.app-nav__host-toggle {
			width: var(--control-height-comfortable);
			height: var(--control-height-comfortable);
		}
		.app-nav__host-link {
			min-height: var(--control-height-comfortable);
		}
	}
</style>

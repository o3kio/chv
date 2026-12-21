<script lang="ts">
	import { page } from '$app/state';
	import { MoreVertical } from 'lucide-svelte';
	import InstanceStatusBadge from './InstanceStatusBadge.svelte';
	import Tooltip from '#lib/components/shared/Tooltip.svelte';
	import { resolveStatusVisual } from '#lib/webui/status-visual.ts';
	import type { InstanceTreeItem } from '#lib/api/types.ts';

	interface Props {
		instance: InstanceTreeItem;
		menuOpen?: boolean;
		onSelect: (vmId: string, vmName: string) => void;
		onContextMenu: (event: MouseEvent, instance: InstanceTreeItem) => void;
		onKebabClick: (event: MouseEvent, instance: InstanceTreeItem) => void;
	}

	let { instance, menuOpen = false, onSelect, onContextMenu, onKebabClick }: Props = $props();

	const active = $derived(
		page.url.pathname === `/vms/${instance.id}` ||
			page.url.pathname.startsWith(`/vms/${instance.id}/`)
	);

	function handleLinkClick(event: MouseEvent) {
		if (
			event.button !== 0 ||
			event.metaKey ||
			event.ctrlKey ||
			event.shiftKey ||
			event.altKey
		) {
			return;
		}
		onSelect(instance.id, instance.name);
	}
</script>

<div
	class="app-nav__instance-row group {active ? 'app-nav__instance-link--active' : ''}"
	data-testid="nav-instance-row"
	data-vm-id={instance.id}
	role="group"
	aria-label={instance.name}
	oncontextmenu={(event) => onContextMenu(event, instance)}
>
	<Tooltip content={'Power state: ' + resolveStatusVisual('power', instance.status).label} pinOnClick={false}>
		{#snippet children(tooltipId)}
			<a
				href="/vms/{instance.id}"
				class="app-nav__instance-link"
				aria-describedby={tooltipId}
				aria-current={active ? 'page' : undefined}
				onclick={handleLinkClick}
			>
				<InstanceStatusBadge status={instance.status} showText={false} />
				<span class="truncate">{instance.name}</span>
			</a>
		{/snippet}
	</Tooltip>
	<button
		type="button"
		class="app-nav__instance-action"
		aria-label="Actions for instance {instance.name}"
		aria-haspopup="menu"
		aria-controls={menuOpen ? 'instance-context-menu' : undefined}
		aria-expanded={menuOpen}
		onclick={(event) => onKebabClick(event, instance)}
	>
		<MoreVertical size={12} aria-hidden="true" />
	</button>
</div>

<style>
	.app-nav__instance-row {
		position: relative;
		display: grid;
		grid-template-columns: minmax(0, 1fr) 1.5rem;
		align-items: center;
		gap: 0.2rem;
		min-height: 1.75rem;
		padding: 0.15rem 0.2rem;
		border-radius: var(--radius-xs);
		color: var(--sidebar-text);
		font-size: var(--chv-text-xs);
		transition:
			background-color 120ms ease-in-out,
			color 120ms ease-in-out;
	}

	.app-nav__instance-row:hover,
	.app-nav__instance-row:focus-within {
		background: var(--sidebar-hover);
		color: var(--sidebar-text-strong);
	}

	.app-nav__instance-row :global(.tooltip-root) {
		display: flex;
		width: 100%;
		min-width: 0;
	}

	.app-nav__instance-link {
		display: grid;
		grid-template-columns: 0.875rem minmax(0, 1fr);
		align-items: center;
		gap: 0.35rem;
		width: 100%;
		min-width: 0;
		min-height: 1.5rem;
		color: inherit;
		text-decoration: none;
	}

	.app-nav__instance-link:focus-visible,
	.app-nav__instance-action:focus-visible {
		outline: 2px solid var(--sidebar-focus);
		outline-offset: 1px;
	}

	.app-nav__instance-action {
		display: grid;
		place-items: center;
		width: 1.5rem;
		height: 1.5rem;
		padding: 0;
		border: 0;
		border-radius: var(--radius-xs);
		background: transparent;
		color: var(--sidebar-text);
		cursor: pointer;
		opacity: 0.65;
		transition:
			opacity 120ms ease-in-out,
			background-color 120ms ease-in-out,
			color 120ms ease-in-out;
	}

	.app-nav__instance-row:hover .app-nav__instance-action,
	.app-nav__instance-row:focus-within .app-nav__instance-action {
		opacity: 1;
	}

	.app-nav__instance-action:hover {
		background: var(--sidebar-hover);
		color: var(--sidebar-text-strong);
	}

	.app-nav__instance-link--active {
		background: var(--sidebar-selected-bg) !important;
		color: var(--sidebar-selected-text) !important;
		box-shadow: inset 2px 0 0 var(--sidebar-selected-indicator);
		font-weight: 600;
	}

	@media (pointer: coarse) {
		.app-nav__instance-row {
			grid-template-columns: minmax(0, 1fr) var(--control-height-comfortable);
			min-height: var(--control-height-comfortable);
			padding-block: 0;
		}
		.app-nav__instance-link,
		.app-nav__instance-action {
			min-width: var(--control-height-comfortable);
			min-height: var(--control-height-comfortable);
		}
		.app-nav__instance-action {
			width: var(--control-height-comfortable);
			height: var(--control-height-comfortable);
		}
	}
</style>

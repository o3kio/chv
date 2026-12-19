<script lang="ts">
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { Database, Search } from 'lucide-svelte';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import { taskStream } from '#lib/stores/task-stream.svelte.ts';
	import { selection } from '#lib/stores/selection.svelte.ts';
	import { clearToken, getStoredRole } from '#lib/api/client.ts';
	import { clearSessionScopedState } from '#lib/shell/session-scope.ts';
	import { toast } from '#lib/stores/toast.svelte.ts';
	import { resolveInstanceActions } from '#lib/shell/instance-actions.ts';
	import { isNavTreeExpanded } from '#lib/shell/nav-infrastructure-tree.ts';
	import { resolveContextMenuInstance } from '#lib/shell/instance-tree.ts';
	import {
		deleteSidebarInstance,
		executeSidebarLifecycleAction,
		powerOffSidebarInstance
	} from '#lib/shell/sidebar-instance-operations.ts';
	import InstanceContextMenu from './InstanceContextMenu.svelte';
	import DeleteInstanceDialog from '#lib/components/vms/DeleteInstanceDialog.svelte';
	import PowerOffInstanceDialog from '#lib/components/vms/PowerOffInstanceDialog.svelte';
	import NavInfrastructureTree from './NavInfrastructureTree.svelte';
	import SidebarTopSections from './SidebarTopSections.svelte';
	import NavGlobalLinks from './NavGlobalLinks.svelte';
	import NavFooterControls from './NavFooterControls.svelte';
	import type { InstanceTreeItem } from '#lib/api/types.ts';

	let openGroups = $state<Record<string, boolean>>({
		'cloud-1': true,
		'hosts': true,
		'design': true
	});
	let searchQuery = $state('');
	let searchExpansionOverrides = $state<Record<string, boolean>>({});
	const normalizedSearchQuery = $derived(searchQuery.trim());
	const isSearching = $derived(normalizedSearchQuery.length > 0);
	let contextMenuVmId = $state<string | null>(null);
	let contextMenuFallback = $state<InstanceTreeItem | null>(null);
	let contextMenuOpen = $state(false);
	let deleteDialogInstance = $state<InstanceTreeItem | null>(null);
	let poweroffDialogInstance = $state<InstanceTreeItem | null>(null);
	let pendingAction = $state<string | null>(null);
	let contextMenuRef = $state<InstanceContextMenu | null>(null);
	const contextMenuInstance = $derived(
		resolveContextMenuInstance(contextMenuVmId, contextMenuFallback, liveState.vms)
	);
	const openMenuVmId = $derived(contextMenuOpen ? contextMenuVmId : null);

	onMount(() => {
		liveState.fetchInventory().catch(() => {});
		liveState.startInventoryPolling();
		taskStream.connect(['vm', 'node', 'network', 'volume', 'image']);

		return () => {
			liveState.stopInventoryPolling();
			taskStream.disconnect();
		};
	});

	function handleSearchInput(event: Event) {
		const nextQuery = (event.currentTarget as HTMLInputElement).value;
		if (nextQuery.trim() !== normalizedSearchQuery) {
			searchExpansionOverrides = {};
		}
		searchQuery = nextQuery;
	}

	function toggleTopGroup(key: string) {
		openGroups[key] = !(openGroups[key] ?? true);
	}

	function toggleGroup(key: string) {
		if (isSearching) {
			const expanded = isNavTreeExpanded(
				openGroups,
				key,
				true,
				searchExpansionOverrides
			);
			searchExpansionOverrides = { ...searchExpansionOverrides, [key]: !expanded };
			return;
		}
		toggleTopGroup(key);
	}

	function handleSelection(type: any, id: string, label: string) {
		selection.select(type, id, label);
	}

	async function handleLogout() {
		try {
			const { createAPIClient } = await import('#lib/api/client.ts');
			await createAPIClient().logout();
		} catch {
			// Best-effort
		} finally {
			clearToken();
			await clearSessionScopedState();
			goto('/login');
		}
	}

	function closeContextMenu() {
		contextMenuVmId = null;
		contextMenuFallback = null;
		contextMenuOpen = false;
	}

	function handleInstanceContextMenu(event: MouseEvent, instance: InstanceTreeItem) {
		event.preventDefault();
		const row = event.currentTarget instanceof HTMLElement ? event.currentTarget : null;
		const clicked = event.target instanceof Element ? event.target : null;
		const trigger =
			clicked?.closest<HTMLElement>('a[href], button') ??
			row?.querySelector<HTMLElement>('a[href], button') ??
			row;
		contextMenuVmId = instance.id;
		contextMenuFallback = instance;
		requestAnimationFrame(() => {
			contextMenuRef?.openAt(event.clientX, event.clientY, trigger);
		});
	}

	function handleKebabClick(event: MouseEvent, instance: InstanceTreeItem) {
		event.preventDefault();
		event.stopPropagation();
		const trigger = event.currentTarget as HTMLElement;
		const rect = trigger.getBoundingClientRect();
		contextMenuVmId = instance.id;
		contextMenuFallback = instance;
		requestAnimationFrame(() => {
			contextMenuRef?.openAt(rect.right - 8, rect.top + 8, trigger);
		});
	}

	function handleInstanceAction(actionId: string) {
		if (!contextMenuInstance || pendingAction) return;
		const inst = contextMenuInstance;

		switch (actionId) {
			case 'open':
				goto(`/vms/${inst.id}`);
				break;
			case 'console':
				goto(`/vms/${inst.id}?tab=console`);
				break;
			case 'start':
			case 'shutdown':
			case 'restart':
				executeLifecycleAction(inst, actionId);
				break;
			case 'poweroff':
				poweroffDialogInstance = inst;
				break;
			case 'migrate':
				goto(`/vms/${inst.id}?migrate=1`);
				break;
			case 'delete':
				deleteDialogInstance = inst;
				break;
			case 'rename':
				toast.info('Rename is not yet supported');
				break;
		}
	}

	async function executeLifecycleAction(inst: InstanceTreeItem, action: string) {
		if (pendingAction) return;
		if (action !== 'start' && action !== 'shutdown' && action !== 'restart') return;
		pendingAction = action;
		try {
			await executeSidebarLifecycleAction(inst, action);
		} finally {
			pendingAction = null;
		}
	}

	async function handleDeleteConfirm() {
		if (!deleteDialogInstance || pendingAction) return false;
		const inst = deleteDialogInstance;
		pendingAction = 'delete';
		try {
			const ok = await deleteSidebarInstance(inst);
			if (ok) deleteDialogInstance = null;
			return ok;
		} finally {
			pendingAction = null;
		}
	}

	async function handlePowerOffConfirm() {
		if (!poweroffDialogInstance || pendingAction) return false;
		const inst = poweroffDialogInstance;
		pendingAction = 'poweroff';
		try {
			const ok = await powerOffSidebarInstance(inst);
			if (ok) poweroffDialogInstance = null;
			return ok;
		} finally {
			pendingAction = null;
		}
	}

	function handleSelectVm(vmId: string, vmName: string) {
		handleSelection('vm', vmId, vmName);
	}
</script>
{#if contextMenuInstance}
	<InstanceContextMenu
		bind:this={contextMenuRef}
		actions={resolveInstanceActions({
			status: contextMenuInstance.status,
			role: getStoredRole(),
			pendingAction
		})}
		onAction={handleInstanceAction}
		onOpenChange={(open) => { contextMenuOpen = open; }}
		onClose={closeContextMenu}
		instanceName={contextMenuInstance.name}
	/>
{/if}
{#if deleteDialogInstance}
	<DeleteInstanceDialog
		bind:open={() => deleteDialogInstance !== null, (v) => { if (!v) deleteDialogInstance = null; }}
		instanceName={deleteDialogInstance.name}
		instanceId={deleteDialogInstance.id}
		onConfirm={handleDeleteConfirm}
		onCancel={() => { deleteDialogInstance = null; }}
	/>
{/if}
{#if poweroffDialogInstance}
	<PowerOffInstanceDialog
		bind:open={() => poweroffDialogInstance !== null, (v) => { if (!v) poweroffDialogInstance = null; }}
		instanceName={poweroffDialogInstance.name}
		instanceId={poweroffDialogInstance.id}
		onConfirm={handlePowerOffConfirm}
		onCancel={() => { poweroffDialogInstance = null; }}
	/>
{/if}

<nav class="flex flex-col h-full gap-4 select-none" aria-label="Primary">
	<!-- Header -->
	<div class="flex items-center gap-3 py-2 px-1">
		<div class="grid place-items-center w-8 h-8 rounded-sm bg-(--action-primary-bg) text-(--action-primary-text)">
			<Database size={16} />
		</div>
		<div class="flex flex-col">
			<div class="text-[0.875rem] font-bold text-(--sidebar-text-strong)">CellHV</div>
			<div class="text-[0.625rem] text-(--sidebar-text-muted) uppercase tracking-wider">Control Plane</div>
		</div>
	</div>

	<!-- Search -->
	<div class="mx-1 flex min-h-8 items-center gap-2 rounded-xs border border-(--sidebar-control-border) bg-(--sidebar-surface) px-2.5 text-(--sidebar-text-muted) transition-colors duration-120 ease-in-out focus-within:border-(--sidebar-focus) focus-within:shadow-[0_0_0_1px_var(--sidebar-focus)] focus-within:text-(--sidebar-text-strong)">
		<Search size={12} class="shrink-0" />
		<input
			type="search"
			placeholder="Search resources..."
			class="min-w-0 flex-1 border-0 bg-transparent py-[0.35rem] px-0 text-(length:--chv-text-xs) text-(--sidebar-text-strong) placeholder:text-(--sidebar-text-muted) focus-visible:outline-hidden"
			value={searchQuery}
			oninput={handleSearchInput}
			aria-label="Search resources"
		/>
	</div>

	<!-- Scrollable content -->
	<div class="flex-1 flex flex-col gap-6 overflow-y-auto pr-2 app-nav__scrollbox">
		<SidebarTopSections {openGroups} onToggleGroup={toggleTopGroup} />

		<NavInfrastructureTree
			{openGroups}
			searchOverrides={searchExpansionOverrides}
			{searchQuery}
			{openMenuVmId}
			onToggleGroup={toggleGroup}
			onSelectVm={handleSelectVm}
			onContextMenu={handleInstanceContextMenu}
			onKebabClick={handleKebabClick}
		/>

		<NavGlobalLinks />
	</div>

	<!-- Footer controls -->
	<NavFooterControls onLogout={handleLogout} />

	<div class="stream-status" title={taskStream.status === 'open' ? 'Live updates connected' : taskStream.status === 'error' ? 'Reconnecting...' : 'Live updates off'}>
		<span class="status-dot" class:connected={taskStream.status === 'open'} class:error={taskStream.status === 'error'} aria-hidden="true"></span>
		<span class="status-label">{taskStream.status === 'open' ? 'Live' : taskStream.status === 'error' ? 'Reconnecting' : 'Off'}</span>
	</div>
</nav>

<style>
	.app-nav__scrollbox::-webkit-scrollbar {
		width: 4px;
	}

	.stream-status {
		display: flex;
		align-items: center;
		gap: 0.35rem;
		padding: 0.25rem 0.75rem;
		font-size: 0.7rem;
		color: var(--sidebar-text-muted);
	}
	.status-dot {
		width: 6px;
		height: 6px;
		border-radius: 50%;
		background: var(--sidebar-status-offline);
	}
	.status-dot.connected {
		background: var(--sidebar-status-online);
	}
	.status-dot.error {
		background: var(--sidebar-status-error);
	}
</style>

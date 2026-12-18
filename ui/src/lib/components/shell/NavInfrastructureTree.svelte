<script lang="ts">
	import { page } from '$app/state';
	import { Box, ChevronDown, Server } from 'lucide-svelte';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import {
		UNASSIGNED_BRANCH_KEY,
		buildNavInfrastructureTree,
		classifyNavTreeState,
		getHostExpansionKey,
		getUnassignedExpansionKey,
		isNavTreeExpanded
	} from '#lib/shell/nav-infrastructure-tree.ts';
	import NavHostBranch from './NavHostBranch.svelte';
	import NavInstanceRow from './NavInstanceRow.svelte';
	import NavInventoryState from './NavInventoryState.svelte';
	import type { InstanceTreeItem } from '#lib/api/types.ts';

	interface Props {
		openGroups: Record<string, boolean>;
		searchOverrides: Record<string, boolean>;
		searchQuery: string;
		openMenuVmId: string | null;
		onToggleGroup: (key: string) => void;
		onSelectVm: (vmId: string, vmName: string) => void;
		onContextMenu: (event: MouseEvent, instance: InstanceTreeItem) => void;
		onKebabClick: (event: MouseEvent, instance: InstanceTreeItem) => void;
	}

	let {
		openGroups,
		searchOverrides,
		searchQuery,
		openMenuVmId,
		onToggleGroup,
		onSelectVm,
		onContextMenu,
		onKebabClick
	}: Props = $props();

	function isActive(href: string, pathname: string): boolean {
		if (href === '/') return pathname === '/';
		return pathname === href || pathname.startsWith(`${href}/`);
	}

	function vmToTreeItem(vm: (typeof liveState.vms)[number]): InstanceTreeItem {
		// #799: `actual_state` is `unknown` when the agent has not observed
		// the VM. Do not downgrade that to `stopped` — an unobserved VM may
		// well be running.
		const status: InstanceTreeItem['status'] =
			vm.actual_state === 'running'
				? 'running'
				: vm.actual_state === 'failed' || vm.actual_state === 'error'
					? 'error'
					: vm.actual_state === 'unknown'
						? 'unknown'
						: 'stopped';
		return {
			id: vm.id,
			name: vm.name,
			nodeId: vm.node_id ?? '',
			status
		};
	}

	const treeVms = $derived(liveState.vms.map(vmToTreeItem));
	const tree = $derived(
		buildNavInfrastructureTree({
			hosts: liveState.nodes,
			vms: treeVms,
			query: searchQuery
		})
	);

	const emptyKind = $derived(
		classifyNavTreeState({
			loading: liveState.inventoryLoading,
			loaded: liveState.inventoryLoaded,
			error: liveState.inventoryError,
			hostCount: liveState.nodes.length,
			vmCount: liveState.vms.length,
			isSearching: tree.isSearching,
			hasMatches: tree.hasMatches
		})
	);

	const cloudExpanded = $derived(
		isNavTreeExpanded(openGroups, 'cloud-1', tree.isSearching, searchOverrides)
	);
	const hostsExpanded = $derived(
		isNavTreeExpanded(openGroups, 'hosts', tree.isSearching, searchOverrides)
	);
	const unassignedExpanded = $derived(
		isNavTreeExpanded(
			openGroups,
			getUnassignedExpansionKey(),
			tree.isSearching,
			searchOverrides
		)
	);
</script>

<div class="flex flex-col gap-1">
	<div class="sidebar-section-label">Resources</div>

	<div class="flex flex-col pl-2">
		<NavInventoryState
			{emptyKind}
			error={liveState.inventoryError}
			normalizedQuery={tree.normalizedQuery}
			onRetry={() => {
				void liveState.fetchInventory().catch(() => {});
			}}
		/>

		{#if emptyKind === null && tree.hasInventory}
			<div class="flex flex-col">
				<button
					type="button"
					class="app-nav__section-toggle"
					aria-expanded={cloudExpanded}
					aria-controls="group-cloud-1"
					onclick={() => onToggleGroup('cloud-1')}
				>
					<ChevronDown size={10} class={!cloudExpanded ? '-rotate-90' : ''} aria-hidden="true" />
					<Server size={12} aria-hidden="true" />
					<span>Default Cloud</span>
				</button>

				{#if cloudExpanded}
					<div
						id="group-cloud-1"
						class="ml-2 pl-2 border-l border-(--sidebar-border) flex flex-col gap-0.5"
					>
						{#if tree.hosts.length > 0}
							<div class="flex flex-col">
								<button
									type="button"
									class="app-nav__section-toggle"
									aria-expanded={hostsExpanded}
									aria-controls="group-hosts"
									onclick={() => onToggleGroup('hosts')}
								>
									<ChevronDown
										size={10}
										class={!hostsExpanded ? '-rotate-90' : ''}
										aria-hidden="true"
									/>
									<Server size={12} aria-hidden="true" />
									<span>Hosts</span>
								</button>

								{#if hostsExpanded}
									<div
										id="group-hosts"
										class="ml-2 pl-2 border-l border-(--sidebar-border) flex flex-col gap-0.5"
									>
										{#each tree.hosts as branch (branch.host.id)}
											<NavHostBranch
												host={branch.host}
												vms={branch.vms}
												expanded={isNavTreeExpanded(
													openGroups,
													getHostExpansionKey(branch.host.id),
													tree.isSearching,
													searchOverrides
												)}
												toggleKey={getHostExpansionKey(branch.host.id)}
												onToggle={onToggleGroup}
												{openMenuVmId}
												{onSelectVm}
												{onContextMenu}
												{onKebabClick}
											/>
										{/each}
									</div>
								{/if}
							</div>
						{/if}

						{#if tree.unassigned}
							<div class="flex flex-col" data-testid="nav-unassigned-branch">
								<button
									type="button"
									class="app-nav__section-toggle app-nav__section-toggle--unassigned"
									aria-expanded={unassignedExpanded}
									aria-controls="group-{UNASSIGNED_BRANCH_KEY}"
									onclick={() => onToggleGroup(getUnassignedExpansionKey())}
								>
									<ChevronDown
										size={10}
										class={!unassignedExpanded ? '-rotate-90' : ''}
										aria-hidden="true"
									/>
									<Server size={12} aria-hidden="true" />
									<span>Unassigned</span>
									<span class="app-nav__branch-hint">Placement pending</span>
								</button>

								{#if unassignedExpanded}
									<div
										id="group-{UNASSIGNED_BRANCH_KEY}"
										class="ml-2 pl-2 border-l border-(--sidebar-border) flex flex-col gap-0.5"
									>
										{#each tree.unassigned.vms as vm (vm.id)}
											<NavInstanceRow
												instance={vm}
												menuOpen={openMenuVmId === vm.id}
												onSelect={onSelectVm}
												{onContextMenu}
												{onKebabClick}
											/>
										{/each}
									</div>
								{/if}
							</div>
						{/if}
					</div>
				{/if}
			</div>
		{/if}

		<a
			href="/vms"
			class="app-nav__infrastructure-link {isActive('/vms', page.url.pathname)
				? 'app-nav__tree-link--active'
				: ''}"
			aria-current={page.url.pathname === '/vms' ? 'page' : undefined}
		>
			<span class="app-nav__tree-spacer" aria-hidden="true"></span>
			<Box size={12} aria-hidden="true" />
			<span class="truncate">Instances</span>
			{#if tree.visibleVmCount > 0}
				<span class="app-nav__tree-count">{tree.visibleVmCount}</span>
			{/if}
		</a>
	</div>
</div>
<style>
	.app-nav__section-toggle {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		width: 100%;
		padding: 0.25rem 0.5rem 0.25rem 0;
		border: 0;
		border-radius: var(--radius-xs);
		background: transparent;
		color: var(--sidebar-text);
		cursor: pointer;
		font-size: var(--chv-text-sm);
		text-align: left;
	}

	.app-nav__section-toggle:hover,
	.app-nav__section-toggle:focus-visible {
		background: var(--sidebar-hover);
		color: var(--sidebar-text-strong);
	}

	.app-nav__section-toggle:focus-visible,
	.app-nav__infrastructure-link:focus-visible {
		outline: 2px solid var(--sidebar-focus);
		outline-offset: 1px;
	}

	.app-nav__section-toggle--unassigned {
		font-size: var(--chv-text-xs);
	}

	.app-nav__branch-hint {
		margin-left: auto;
		font-size: 9px;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--sidebar-text-muted);
	}

	.app-nav__infrastructure-link {
		display: grid;
		grid-template-columns: 0.75rem 0.875rem minmax(0, 1fr) auto;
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

	.app-nav__infrastructure-link:hover {
		background: var(--sidebar-hover);
		color: var(--sidebar-text-strong);
	}

	.app-nav__tree-spacer {
		width: 0.75rem;
	}

	.app-nav__tree-count {
		font-size: 10px;
		color: var(--sidebar-text-muted);
	}

	.app-nav__tree-link--active {
		background: var(--sidebar-selected-bg) !important;
		color: var(--sidebar-selected-text) !important;
		border-left: 2px solid var(--sidebar-selected-indicator);
		padding-left: calc(0.5rem - 2px);
		font-weight: 600;
	}
</style>

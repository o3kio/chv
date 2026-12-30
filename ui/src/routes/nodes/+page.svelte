<script lang="ts">
	import type { PageData } from './$types';
	import { onMount } from 'svelte';
	import InventoryListPage from '#lib/components/shell/InventoryListPage.svelte';
	import AddHostControl from '#lib/components/nodes/AddHostControl.svelte';
	import NodeEnrollmentSidebar from '#lib/components/nodes/NodeEnrollmentSidebar.svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import { getPageDefinition } from '#lib/shell/app-shell.ts';
	import {
		nodeObservationLabel,
		nodeObservationTone,
		nodeStateLabel,
		nodeStateTone
	} from '#lib/webui/node-state.ts';
	import type { TableSortState } from '#lib/components/shared/datatable/useTableSorting.ts';
	import {
		clearFiltersHref,
		filterChangeHref,
		pageChangeHref,
		sortChangeHref
	} from '#lib/webui/list-query.ts';
	import { NODE_FILTER_KEYS } from '#lib/webui/nodes-load.ts';
	import { AlertCircle } from 'lucide-svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';

	let { data }: { data: PageData } = $props();

	const model = $derived(data.nodes);
	const enrollment = $derived(data.enrollment);
	const items = $derived(model.items);
	const receivedAtMs = $derived(model.metadata_received_at_ms ?? null);
	let nowMs = $state(Date.now());

	onMount(() => {
		const timer = setInterval(() => {
			nowMs = Date.now();
		}, 1000);
		return () => clearInterval(timer);
	});

	const pageDef = getPageDefinition('/nodes');

	const filters = [
		{ key: 'query', label: 'Search', type: 'text' as const, placeholder: 'Filter by host name or cloud...' },
		{
			key: 'state',
			label: 'State',
			type: 'select' as const,
			options: [
				{ value: 'HostReady', label: 'Host Ready' },
				{ value: 'StorageReady', label: 'Storage Ready' },
				{ value: 'NetworkReady', label: 'Network Ready' },
				{ value: 'TenantReady', label: 'Tenant Ready' },
				{ value: 'Degraded', label: 'Degraded' },
				{ value: 'Draining', label: 'Draining' },
				{ value: 'Maintenance', label: 'Maintenance' },
				{ value: 'Failed', label: 'Failed' },
				{ value: 'Unreachable', label: 'Unreachable' },
				{ value: 'Discovered', label: 'Discovered' },
				{ value: 'Bootstrapping', label: 'Bootstrapping' },
				{ value: 'Unknown', label: 'Unknown' },
				{ value: 'online', label: 'Online (any ready)' },
				{ value: 'offline', label: 'Offline' },
				{ value: 'error', label: 'Error' }
			]
		},
		{
			key: 'maintenance',
			label: 'Maintenance',
			type: 'select' as const,
			options: [
				{ value: 'true', label: 'In maintenance' },
				{ value: 'false', label: 'Not in maintenance' }
			]
		}
	];

	function handleFilterChange(key: string, value: unknown) {
		goto(filterChangeHref(page.url, key, value), { reset: false });
	}

	function handleClearFilters() {
		goto(clearFiltersHref(page.url, NODE_FILTER_KEYS));
	}

	function handleSortChange(sort: TableSortState) {
		goto(sortChangeHref(page.url, sort), { reset: false });
	}

	function handlePageChange(nextPage: number) {
		goto(pageChangeHref(page.url, nextPage), { reset: false });
	}

	const columns = [
		{ key: 'name', label: 'Host', sortable: true },
		{ key: 'cluster', label: 'Cloud', sortable: true },
		{ key: 'state', label: 'Status', sortable: true },
		{ key: 'observation', label: 'Last observed' },
		{ key: 'cpu', label: 'CPU capacity', align: 'right' as const, sortable: true },
		{ key: 'memory', label: 'Memory capacity', align: 'right' as const, sortable: true },
		{ key: 'storage', label: 'Storage capacity', align: 'right' as const, sortable: true },
		{ key: 'hypervisor_capabilities', label: 'Hypervisor', sortable: true },
		{ key: 'version', label: 'Version', sortable: true }
	];

	const tableRows = $derived(items.map(item => ({
		...item,
		state: {
			label: nodeStateLabel(item.state, item.placement, nowMs, receivedAtMs),
			tone: nodeStateTone(item.state, item.health, item.placement, nowMs, receivedAtMs, item.maintenance)
		},
		observation: {
			label: nodeObservationLabel(item.placement, nowMs, receivedAtMs),
			tone: nodeObservationTone(item.placement, nowMs, receivedAtMs)
		},
		hypervisor_capabilities: item.hypervisor_capabilities?.includes('kvm') ? 'KVM' : '—'
	})));

	const unhealthyNodes = $derived(
		items.filter(
			(n) => nodeStateTone(n.state, n.health, n.placement, nowMs, receivedAtMs, n.maintenance) !== 'healthy'
		)
	);
	const attentionNodes = $derived(
		items
			.filter(
				(n) =>
					n.alerts > 0 ||
					nodeStateTone(n.state, n.health, n.placement, nowMs, receivedAtMs, n.maintenance) !== 'healthy'
			)
			.slice(0, 3)
	);

	const metrics = $derived([
		{ label: 'Matching hosts', value: model.page.totalItems, color: 'neutral' as const },
		{ label: 'On this page', value: items.length, color: 'neutral' as const },
		{
			label: 'Ready (page)',
			value: items.filter(
				(n) => nodeStateTone(n.state, n.health, n.placement, nowMs, receivedAtMs, n.maintenance) === 'healthy'
			).length,
			color: 'primary' as const
		},
		{ label: 'Needs attention (page)', value: unhealthyNodes.length, color: unhealthyNodes.length > 0 ? 'warning' as const : 'neutral' as const }
	]);
</script>

<InventoryListPage
	page={pageDef}
	{filters}
	activeFilters={model.filters.current}
	{metrics}
	onFilterChange={handleFilterChange}
	onClearFilters={handleClearFilters}
	state={model.state}
	stale={model.stale ?? false}
	emptyTitle="No hosts found"
	emptyDescription="Adjust your search criteria or enroll a new host."
	emptyHint="Use Add host to issue a one-time enrollment invitation for a fresh compute node."
	{columns}
	rows={tableRows}
	rowHref={(row) => `/nodes/${row.node_id}`}
	sort={model.sort}
	onSortChange={handleSortChange}
	pagination={model.page}
	onPageChange={handlePageChange}
>
	{#snippet headerActions()}
		<AddHostControl
			loadState={enrollment.state}
			capabilities={enrollment.capabilities}
			error={enrollment.error}
		/>
	{/snippet}

	{#snippet sidebar()}
		<NodeEnrollmentSidebar overview={enrollment} />
		<SectionCard title="Host health" icon={AlertCircle} badgeLabel={String(attentionNodes.length)}>
			{#if attentionNodes.length === 0}
				<p class="empty-hint">No host on this page reports degradation or active alerts.</p>
			{:else}
				<ul class="attention-list">
					{#each attentionNodes as node}
						<li>
							<a href={`/nodes/${node.node_id}`} class="attention-card">
								<div class="attention-card__main">
									<span class="res-name">{node.name}</span>
									<span class="res-issue">{node.alerts} alerts / {nodeStateLabel(node.state, node.placement, nowMs, receivedAtMs)}</span>
								</div>
							</a>
						</li>
					{/each}
				</ul>
			{/if}
		</SectionCard>
	{/snippet}
</InventoryListPage>

<style>
	.attention-list {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
		list-style: none;
		padding: 0;
		margin: 0;
	}

	.attention-card {
		display: flex;
		align-items: center;
		min-height: 44px;
		padding: 0.5rem 0.75rem;
		background: var(--bg-surface-muted);
		border-radius: var(--radius-xs);
		color: var(--chv-color-neutral-800);
		border-left: 2px solid var(--color-danger);
	}

	.attention-card__main {
		display: flex;
		flex-direction: column;
		gap: 0.125rem;
	}

	.res-name {
		font-size: 11px;
		font-weight: 800;
		color: var(--chv-color-neutral-900);
	}

	.res-issue {
		font-size: 9px;
		color: var(--color-danger);
		font-weight: 700;
		text-transform: uppercase;
	}
</style>

<script lang="ts">
import type { PageData } from './$types';
import { onMount } from 'svelte';
	import InventoryListPage from '#lib/components/shell/InventoryListPage.svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import { getPageDefinition } from '#lib/shell/app-shell.ts';
	import {
		nodeObservationLabel,
		nodeObservationTone,
		nodeStateLabel,
		nodeStateTone
	} from '#lib/webui/node-state.ts';
	import { AlertCircle } from 'lucide-svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';

	let { data }: { data: PageData } = $props();

	const model = $derived(data.nodes);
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
				{ value: 'Unknown', label: 'Unknown' }
			]
		},
		{ key: 'maintenance', label: 'Maintenance', type: 'boolean' as const }
	];

	function handleFilterChange(key: string, value: unknown) {
		const newParams = new URLSearchParams(page.url.searchParams.toString());
		if (value === '' || value === 'all' || value === false) {
			newParams.delete(key);
		} else {
			newParams.set(key, String(value));
		}
		goto(`?${newParams.toString()}`, { reset: false });
	}

	function handleClearFilters() {
		goto(page.url.pathname);
	}

	const columns = [
		{ key: 'name', label: 'Host' },
		{ key: 'cluster', label: 'Cloud' },
		{ key: 'state', label: 'Status' },
		{ key: 'observation', label: 'Last observed' },
		{ key: 'cpu', label: 'CPU capacity', align: 'right' as const },
		{ key: 'memory', label: 'Memory capacity', align: 'right' as const },
		{ key: 'storage', label: 'Storage capacity', align: 'right' as const },
		{ key: 'hypervisor_capabilities', label: 'Hypervisor' },
		{ key: 'version', label: 'Version' }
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
		{ label: 'Hosts', value: items.length, color: 'neutral' as const },
		{
			label: 'Ready',
			value: items.filter(
				(n) => nodeStateTone(n.state, n.health, n.placement, nowMs, receivedAtMs, n.maintenance) === 'healthy'
			).length,
			color: 'primary' as const
		},
		{ label: 'Needs attention', value: unhealthyNodes.length, color: unhealthyNodes.length > 0 ? 'warning' as const : 'neutral' as const }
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
	emptyHint="New hosts must be enrolled via the control-plane CLI."
	{columns}
	rows={tableRows}
	rowHref={(row) => `/nodes/${row.node_id}`}
>
	{#snippet sidebar()}
		<SectionCard title="Host health" icon={AlertCircle} badgeLabel={String(attentionNodes.length)}>
			{#if attentionNodes.length === 0}
				<p class="empty-hint">No host reports degradation or active alerts.</p>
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
</style>

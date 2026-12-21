<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import type { PageData } from './$types';
	import InventoryListPage from '#lib/components/shell/InventoryListPage.svelte';
	import CreateVMModal from '#lib/components/vms/CreateVMModal.svelte';
	import InstancesBulkPanel from '#lib/components/vms/InstancesBulkPanel.svelte';
	import VmListSidebar from '#lib/components/vms/VmListSidebar.svelte';
	import { createVmBulkWorkbench } from '#lib/webui/vm-bulk-workbench.svelte.ts';
	import { getPageDefinition } from '#lib/shell/app-shell.ts';
	import RouteIntentHandler from '#lib/components/shell/RouteIntentHandler.svelte';
	import { mapPowerTone } from '#lib/shell/power-tone.ts';
	import type { VmListItem } from '#lib/bff/types.ts';
	import type { TableSortState } from '#lib/components/shared/datatable/useTableSorting.ts';
	import {
		clearFiltersHref,
		filterChangeHref,
		pageChangeHref,
		sortChangeHref
	} from '#lib/webui/list-query.ts';
	import { VM_FILTER_ALIASES, VM_FILTER_KEYS } from '#lib/webui/vms-load.ts';
	import { Plus } from 'lucide-svelte';
	import { goto } from '$app/navigation';
	import { page as appPage } from '$app/state';

	let { data }: { data: PageData } = $props();

	let modalOpen = $state(false);
	const model = $derived(data.vms);
	const items = $derived(model.items);

	const bulk = createVmBulkWorkbench({
		items: () => items,
		page: () => model.page,
		urlSearch: () => appPage.url.search
	});

	const pageDef = getPageDefinition('/vms');

	const filters = [
		{ key: 'query', label: 'Search', type: 'text' as const, placeholder: 'Name or host...' },
		{
			key: 'powerState',
			label: 'Power',
			type: 'select' as const,
			options: [
				{ value: 'running', label: 'Running' },
				{ value: 'stopped', label: 'Stopped' },
				{ value: 'paused', label: 'Paused' },
				{ value: 'crashed', label: 'Crashed' },
				{ value: 'failed', label: 'Failed' },
				{ value: 'created', label: 'Created' },
				{ value: 'deleted', label: 'Deleted' },
				{ value: 'unknown', label: 'Unknown' }
			]
		},
		{
			key: 'health',
			label: 'Health',
			type: 'select' as const,
			options: [
				{ value: 'healthy', label: 'Healthy' },
				{ value: 'warning', label: 'Warning' },
				{ value: 'critical', label: 'Critical' },
				{ value: 'degraded', label: 'Degraded' },
				{ value: 'failed', label: 'Failed' },
				{ value: 'unknown', label: 'Unknown' }
			]
		},
		{ key: 'nodeId', label: 'Host', type: 'text' as const, placeholder: 'Host ID...' }
	];

	function handleFilterChange(key: string, value: unknown) {
		goto(
			filterChangeHref(appPage.url, key, value, { aliases: VM_FILTER_ALIASES[key] }),
			{ reset: false }
		);
	}

	function handleClearFilters() {
		goto(clearFiltersHref(appPage.url, VM_FILTER_KEYS));
	}

	function handleSortChange(sort: TableSortState) {
		goto(sortChangeHref(appPage.url, sort), { reset: false });
	}

	function handlePageChange(page: number) {
		goto(pageChangeHref(appPage.url, page), { reset: false });
	}

	const columns = [
		{ key: 'name', label: 'Instance', sortable: true },
		{ key: 'node_id', label: 'Host', sortable: true },
		{ key: 'power_state', label: 'Power state', align: 'center' as const, sortable: true },
		{ key: 'health', label: 'Health', sortable: true },
		{ key: 'cpu', label: 'vCPUs', align: 'right' as const, sortable: true },
		{ key: 'memory', label: 'Allocated memory', align: 'right' as const, sortable: true },
		{ key: 'last_task', label: 'Last task', sortable: true }
	];

	function mapHealthTone(health: string): string {
		switch (health.trim().toLowerCase()) {
			case 'healthy': return 'healthy';
			case 'warning': return 'warning';
			case 'critical': return 'failed';
			default: return 'neutral';
		}
	}

	// #799: an `Unknown`/empty health is "not observed", not an unhealthy
	// signal. Compare case-insensitively because legacy agents report
	// `Healthy` while core-managed agents report `Unknown`.
	function isUnhealthy(health: string | undefined): boolean {
		const h = (health ?? '').trim().toLowerCase();
		return h !== '' && h !== 'healthy' && h !== 'unknown';
	}

	// `power_state` is the CP projection unless `power_state_source` says the
	// value was actually observed. Only observed states get a real tone; a
	// `Failed` authority signal keeps its failure tone.
	function stateTone(item: VmListItem): string {
		if (item.power_state_source === 'unknown' || !item.power_state?.trim()) return 'neutral';
		if (item.power_state_source === 'observed' && !item.observed_power_state) return 'neutral';
		if (item.power_state_source && item.power_state_source !== 'observed') {
			return item.power_state_source === 'authority' ? mapPowerTone(item.power_state) : 'neutral';
		}
		return mapPowerTone(item.power_state);
	}

	// #799: `power_state` is the CP projection unless the source says the
	// value was actually observed. Qualify non-observed states so the UI
	// never presents the projection as an observation.
	function stateLabel(item: VmListItem): string {
		const source = item.power_state_source;
		if (source === 'unknown' || !item.power_state?.trim()) {
			return 'Not observed';
		}
		if (source === 'observed' && !item.observed_power_state) {
			return 'Not observed';
		}
		if (source && source !== 'observed') {
			return `${item.power_state} (${source})`;
		}
		return item.power_state;
	}

	function observedState(item: VmListItem): string {
		return (item.observed_power_state ?? '').toLowerCase();
	}

	function desiredState(item: VmListItem): string {
		return (item.desired_power_state ?? item.power_state).toLowerCase();
	}

	const observedRunning = $derived(items.filter(v => observedState(v) === 'running').length);
	const desiredRunning = $derived(items.filter(v => desiredState(v) === 'running').length);
	const observedUnknown = $derived(items.filter(v => !v.observed_power_state).length);

	const tableRows = $derived(items.map(item => ({
		...item,
		power_state: {
			label: stateLabel(item),
			tone: stateTone(item),
			domain: 'power' as const,
			value: item.observed_power_state ?? item.power_state,
			source: item.power_state_source ?? (item.observed_power_state ? 'observed' : 'unknown')
		},
		health: { label: item.health, tone: mapHealthTone(item.health), domain: 'health' as const, value: item.health }
	})));

	const attentionVms = $derived(items.filter(v => isUnhealthy(v.health) || (v.alerts ?? 0) > 0).slice(0, 3));
	const attentionCount = $derived(items.filter(v => isUnhealthy(v.health) || (v.alerts ?? 0) > 0).length);

	const metrics = $derived([
		{ label: 'Matching instances', value: model.page.totalItems, color: 'neutral' as const },
		{
			label: 'Observed running (page)',
			value: observedRunning,
			color: 'primary' as const,
			description: 'Agent-reported power state. ' + observedUnknown + ' of ' + items.length + ' instances on this page have no observation; desired state is counted separately.'
		},
		{
			label: 'Desired running (page)',
			value: desiredRunning,
			color: 'accent' as const,
			description: 'Control-plane desired projection; it does not confirm observed runtime state.'
		},
		{ label: 'Attention (page)', value: attentionCount, color: attentionCount > 0 ? 'warning' as const : 'neutral' as const }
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
	emptyTitle="No instances match these filters"
	emptyDescription="No instances match the current filters."
	emptyHint="Adjust the filters, or create an instance to get started."
	{columns}
	rows={tableRows}
	rowHref={(row) => `/vms/${row.vm_id}`}
	sort={model.sort}
	onSortChange={handleSortChange}
	pagination={model.page}
	onPageChange={handlePageChange}
	selectable
	selectedIds={bulk.selectedIds}
	rowId={(row) => String(row.vm_id ?? '')}
	selectionRowLabel={(row) => `${String(row.name ?? '')} (${String(row.vm_id ?? '')})`}
	onSelectionChange={(ids) => bulk.setSelection(ids)}
	selectionLabel="instances on this page"
>
	{#snippet tableToolbar()}
		<InstancesBulkPanel {bulk} page={model.page} />
	{/snippet}

	{#snippet headerActions()}
		<Button variant="primary" onclick={() => (modalOpen = true)}>
			<Plus size={14} />
			Create instance
		</Button>
	{/snippet}

	{#snippet sidebar()}
		<VmListSidebar
			{items}
			totalItems={model.page.totalItems}
			{observedRunning}
			{desiredRunning}
			{observedUnknown}
			{attentionVms}
		/>
	{/snippet}
</InventoryListPage>

<RouteIntentHandler intent="createInstance" onOpen={() => (modalOpen = true)} />
<CreateVMModal bind:open={modalOpen} onSuccess={() => {}} />

<style>
	:global(.inventory-page) {
		gap: 0.625rem;
	}

	:global(.inventory-page .section-header) {
		gap: 0.5rem;
	}

	:global(.inventory-page .section-header h1) {
		font-size: clamp(2.1rem, 3vw, 2.65rem);
	}

	:global(.inventory-page .section-header__meta) {
		gap: 0.65rem 1rem;
	}

	:global(.inventory-page .section-header__meta p) {
		max-width: 38rem;
		line-height: 1.5;
	}

	:global(.inventory-metrics) {
		grid-template-columns: repeat(4, minmax(0, 1fr));
	}

	:global(.inventory-main) {
		grid-template-columns: minmax(0, 1.7fr) minmax(17rem, 18.5rem);
		gap: 0.75rem;
	}

	:global(.inventory-controls) {
		border-radius: var(--radius-sm);
	}

	:global(.inventory-table-area) {
		min-width: 0;
	}

	@media (max-width: 900px) {
		:global(.inventory-metrics) {
			grid-template-columns: 1fr;
		}
	}
</style>

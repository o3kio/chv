<script lang="ts">
import Button from '#lib/components/primitives/Button.svelte';
	import type { PageData } from './$types';
	import InventoryListPage from '#lib/components/shell/InventoryListPage.svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import CreateVMModal from '#lib/components/vms/CreateVMModal.svelte';
	import { getPageDefinition } from '#lib/shell/app-shell.ts';
	import RouteIntentHandler from '#lib/components/shell/RouteIntentHandler.svelte';
	import { mapPowerTone } from '#lib/shell/power-tone.ts';
	import type { VmListItem } from '#lib/bff/types.ts';
	import { Plus, Activity, AlertCircle } from 'lucide-svelte';
	import { goto } from '$app/navigation';
	import { page as appPage } from '$app/state';

	let { data }: { data: PageData } = $props();

	let modalOpen = $state(false);
	const model = $derived(data.vms);
	const items = $derived(model.items);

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
				{ value: 'crashed', label: 'Crashed' }
			]
		},
		{
			key: 'health',
			label: 'Health',
			type: 'select' as const,
			options: [
				{ value: 'healthy', label: 'Healthy' },
				{ value: 'warning', label: 'Warning' },
				{ value: 'critical', label: 'Critical' }
			]
		}
	];

	function handleFilterChange(key: string, value: unknown) {
		const newParams = new URLSearchParams(appPage.url.searchParams.toString());
		if (value === '' || value === 'all') {
			newParams.delete(key);
		} else {
			newParams.set(key, String(value));
		}
		goto(`?${newParams.toString()}`, { reset: false });
	}

	function handleClearFilters() {
		goto(appPage.url.pathname);
	}

	const columns = [
		{ key: 'name', label: 'Instance' },
		{ key: 'node_id', label: 'Host' },
		{ key: 'power_state', label: 'Power state', align: 'center' as const },
		{ key: 'health', label: 'Health' },
		{ key: 'cpu', label: 'vCPUs', align: 'right' as const },
		{ key: 'memory', label: 'Allocated memory', align: 'right' as const },
		{ key: 'last_task', label: 'Last task' }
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
		power_state: { label: stateLabel(item), tone: stateTone(item) },
		health: { label: item.health, tone: mapHealthTone(item.health) }
	})));

	const attentionVms = $derived(items.filter(v => isUnhealthy(v.health) || (v.alerts ?? 0) > 0).slice(0, 3));
	const attentionCount = $derived(items.filter(v => isUnhealthy(v.health) || (v.alerts ?? 0) > 0).length);

	const metrics = $derived([
		{ label: 'Instances', value: items.length, color: 'neutral' as const },
		{ label: 'Observed Running', value: observedRunning, color: 'primary' as const },
		{ label: 'Desired Running', value: desiredRunning, color: 'accent' as const },
		{ label: 'Attention', value: attentionCount, color: attentionCount > 0 ? 'warning' as const : 'neutral' as const }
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
>
	{#snippet headerActions()}
		<Button variant="primary" onclick={() => (modalOpen = true)}>
			<Plus size={14} />
			Create instance
		</Button>
	{/snippet}

	{#snippet sidebar()}
		<SectionCard title="Instance summary" icon={Activity} badgeLabel={items.length > 0 ? 'Live' : 'Idle'}>
			<div class="dispatch-cue">
				<p>Observed and desired power states are reported separately.</p>
				<span>
					{#if items.length > 0}
						{observedRunning} observed running and {desiredRunning} desired running across {items.length} instances{#if observedUnknown > 0} ({observedUnknown} without an observation){/if}.
					{:else}
						No instances have been reported yet.
					{/if}
				</span>
			</div>
		</SectionCard>

		<SectionCard title="Needs attention" icon={AlertCircle} badgeLabel={String(attentionVms.length)}>
			{#if attentionVms.length === 0}
				<p class="empty-hint">No instance reports degradation or active alerts.</p>
			{:else}
				<ul class="attention-list">
					{#each attentionVms as vm}
						<li>
							<a href={`/vms/${vm.vm_id}`} class="attention-card">
								<div class="attention-card__main">
									<span class="res-name">{vm.name}</span>
									<span class="res-issue">{vm.alerts || 0} alerts / {vm.health}</span>
								</div>
							</a>
						</li>
					{/each}
				</ul>
			{/if}
		</SectionCard>
	{/snippet}
</InventoryListPage>

<RouteIntentHandler intent="createInstance" onOpen={() => (modalOpen = true)} />
<CreateVMModal bind:open={modalOpen} onSuccess={() => {}} />

<style>
	.dispatch-cue {
		display: flex;
		flex-direction: column;
		gap: 0.45rem;
		padding: 0.1rem 0;
	}

	.dispatch-cue p {
		margin: 0;
		font-size: var(--chv-text-sm);
		line-height: 1.45;
		color: var(--shell-text);
	}

	.dispatch-cue span {
		font-size: var(--chv-text-xs);
		line-height: 1.5;
		color: var(--shell-text-muted);
	}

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

<script lang="ts">
	import InventoryTable from '#lib/components/shell/InventoryTable.svelte';
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import { nodeDetailTone, nodeVmColumns } from '#lib/webui/node-detail-view.ts';
	import { healthPresentation } from '#lib/webui/detail-presentation.ts';
	import type { NodeDetailModel } from '#lib/webui/node-detail-model.ts';

	interface Props {
		vms: NodeDetailModel['hosted_vms'];
	}

	let { vms }: Props = $props();

	const vmRows = $derived(
		vms.map((v) => {
			// #799: qualify a non-observed state so the projection is never presented as an observation.
			const source = v.power_state_source;
			const label = source && source !== 'observed' ? `${v.power_state} (${source})` : v.power_state;
			const tone = source && source !== 'observed' && source !== 'authority' ? 'unknown' : nodeDetailTone(v.power_state);
			const health = healthPresentation(v.health, 'No instance health signal was supplied.');
			return {
				...v,
				power_state: {
					label: label || 'Not observed',
					tone,
					domain: 'power' as const,
					value: v.observed_power_state ?? v.power_state,
					source: source ?? (v.observed_power_state ? 'observed' : 'unknown')
				},
				health: { label: health.value, tone: health.tone, domain: 'health' as const, value: health.value }
			};
		})
	);
</script>

{#if vms.length === 0}
	<p class="empty-hint">No instances are placed on this host.</p>
{:else}
	<InventoryTable
		columns={nodeVmColumns}
		rows={vmRows}
		rowHref={(row) => (row.vm_id ? `/vms/${row.vm_id}` : null)}
	>
		{#snippet cell({ column, row }: { column: any; row: Record<string, any> })}
			{#if column.key === 'name'}
				{#if row.vm_id}
					<a class="cell-link" href={`/vms/${row.vm_id}`}>{row.name || row.vm_id}</a>
				{:else}
					<span class="cell-text">{row.name || 'Not available'}</span>
				{/if}
			{:else if column.key === 'power_state' || column.key === 'health'}
				<StatusBadge
					label={row[column.key].label}
					tone={row[column.key].tone}
					domain={row[column.key].domain}
					value={row[column.key].value}
					source={row[column.key].source}
					domainLabelOverride={row[column.key].domain ? row[column.key].label : undefined}
				/>
			{:else}
				<span class="cell-text">{row[column.key] || 'Not available'}</span>
			{/if}
		{/snippet}
	</InventoryTable>
{/if}

<style>
	.empty-hint {
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		text-align: center;
		padding: 1rem 0;
	}

	.cell-link {
		color: var(--shell-text);
		font-weight: 600;
		text-decoration: none;
	}

	.cell-link:hover {
		color: var(--shell-accent);
		text-decoration: underline;
	}
</style>

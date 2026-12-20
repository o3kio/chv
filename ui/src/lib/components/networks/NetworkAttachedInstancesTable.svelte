<script lang="ts">
	import InventoryTable from '#lib/components/shell/InventoryTable.svelte';
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import type { NetworkDetailModel } from '#lib/webui/network-detail-model.ts';
	import {
		networkAddressingPresentation,
		networkStatusTone
	} from '#lib/webui/network-detail-view.ts';

	interface Props {
		detail: NetworkDetailModel;
	}

	let { detail }: Props = $props();

	const vmColumns = [
		{ key: 'display_name', label: 'Instance' },
		{ key: 'ip_address', label: 'IP address' },
		{ key: 'mac_address', label: 'MAC address' },
		{ key: 'runtime_status', label: 'State', align: 'center' as const },
		{ key: 'addressing_mode', label: 'Addressing', align: 'center' as const }
	];

	const addressing = $derived(networkAddressingPresentation(detail.ipam_mode));
	const vmRows = $derived(
		detail.attached_vms.map((vm) => ({
			...vm,
			display_name: vm.display_name || vm.vm_id || 'Not available',
			ip_address: vm.ip_address || 'Not observed',
			mac_address: vm.mac_address || 'Not observed',
			runtime_status: {
				label: vm.runtime_status || 'Not observed',
				tone: networkStatusTone(vm.runtime_status)
			},
			addressing_mode: addressing
		}))
	);
</script>

{#if detail.attached_vms.length === 0}
	<p class="empty-hint">No instances are attached to this network.</p>
{:else}
	<InventoryTable
		columns={vmColumns}
		rows={vmRows}
		rowHref={(row) => (row.vm_id ? `/vms/${row.vm_id}` : null)}
	>
		{#snippet cell({ column, row }: { column: any; row: Record<string, any> })}
			{#if column.key === 'display_name'}
				{#if row.vm_id}
					<a class="cell-link" href={`/vms/${row.vm_id}`}>{row.display_name}</a>
				{:else}
					<span class="cell-text">{row.display_name}</span>
				{/if}
			{:else if column.key === 'runtime_status' || column.key === 'addressing_mode'}
				<StatusBadge label={row[column.key].label} tone={row[column.key].tone} />
			{:else}
				<span class="cell-text">{row[column.key]}</span>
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

<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import InventoryTable from '#lib/components/shell/InventoryTable.svelte';
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import { Database, Network } from 'lucide-svelte';
	import type { ShellTone } from '#lib/shell/app-shell.ts';
	import type { AttachedNic, AttachedVolume } from '#lib/bff/types.ts';
	import { healthPresentation } from '#lib/webui/detail-presentation.ts';
	import { diskSerialPresentation } from '#lib/webui/vm-disks.ts';

	interface Props {
		volumes?: AttachedVolume[];
		nics?: AttachedNic[];
	}

	let { volumes = [], nics = [] }: Props = $props();

	const volumeColumns = [
		{ key: 'name', label: 'Volume' },
		{ key: 'size', label: 'Size', align: 'right' as const },
		{ key: 'device_name', label: 'Device' },
		{ key: 'serial', label: 'Serial' },
		{ key: 'health', label: 'Health', align: 'center' as const }
	];

	const nicColumns = [
		{ key: 'network_name', label: 'Network' },
		{ key: 'ip_address', label: 'IP address' },
		{ key: 'mac_address', label: 'MAC address' },
		{ key: 'addressing_mode', label: 'Addressing', align: 'center' as const }
	];

	const volumeRows = $derived(
		volumes.map((v) => {
			const h = healthPresentation(v.health, 'No volume health signal was supplied.');
			return {
				...v,
				name: v.name || v.volume_id || 'Not available',
				size: v.size || 'Not available',
				device_name: v.device_name || 'Not observed',
				serial: diskSerialPresentation(v.serial),
				health: { label: h.value, tone: h.tone }
			};
		})
	);

	const nicRows = $derived(
		nics.map((n) => {
			const rawMode = n.addressing_mode?.trim().toLowerCase() ?? '';
			const mode =
				rawMode === 'internal' || rawMode === 'chv'
					? { label: 'DHCP', tone: 'healthy' as ShellTone }
					: rawMode === 'external'
						? { label: 'External', tone: 'warning' as ShellTone }
						: rawMode === 'static' || rawMode === 'none'
							? { label: 'Static', tone: 'warning' as ShellTone }
							: rawMode
								? { label: n.addressing_mode, tone: 'unknown' as ShellTone }
								: { label: 'Not observed', tone: 'unknown' as ShellTone };
			return {
				...n,
				network_name: n.network_name || n.network_id || 'Not available',
				ip_address: n.ip_address || 'Not observed',
				mac_address: n.mac_address || 'Not observed',
				addressing_mode: mode
			};
		})
	);
</script>

<SectionCard title="Volumes" icon={Database} badgeLabel={String(volumes.length)}>
	{#if volumes.length === 0}
		<p class="empty-hint">No volumes are attached to this instance.</p>
	{:else}
		<InventoryTable
			columns={volumeColumns}
			rows={volumeRows}
			rowHref={(row) => (row.volume_id ? `/volumes/${row.volume_id}` : null)}
		>
			{#snippet cell({ column, row }: { column: any; row: Record<string, any> })}
				{#if column.key === 'name'}
					{#if row.volume_id}
						<a class="cell-link" href={`/volumes/${row.volume_id}`}>{row.name}</a>
					{:else}
						<span class="cell-text">{row.name}</span>
					{/if}
				{:else if column.key === 'serial'}
					{#if row.serial}
						<span class="cell-text" data-testid={`volume-serial-${row.volume_id}`}><code>{row.serial.serial}</code><br />{row.serial.byIdPath}</span>
					{/if}
				{:else if column.key === 'health'}
					<StatusBadge label={row.health.label} tone={row.health.tone} />
				{:else}
					<span class="cell-text">{row[column.key]}</span>
				{/if}
			{/snippet}
		</InventoryTable>
	{/if}
</SectionCard>

<SectionCard title="Networks" icon={Network} badgeLabel={String(nics.length)}>
	{#if nics.length === 0}
		<p class="empty-hint">No networks are attached to this instance.</p>
	{:else}
		<InventoryTable columns={nicColumns} rows={nicRows}>
			{#snippet cell({ column, row }: { column: any; row: Record<string, any> })}
				{#if column.key === 'network_name'}
					{#if row.network_id}
						<a class="cell-link" href={`/networks/${row.network_id}`}>{row.network_name}</a>
					{:else}
						<span class="cell-text">{row.network_name}</span>
					{/if}
				{:else if column.key === 'addressing_mode'}
					<StatusBadge label={row.addressing_mode.label} tone={row.addressing_mode.tone} />
				{:else}
					<span class="cell-text">{row[column.key]}</span>
				{/if}
			{/snippet}
		</InventoryTable>
	{/if}
</SectionCard>

<style>
	.empty-hint {
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		text-align: center;
		padding: 1rem 0;
		margin: 0;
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

	@media (pointer: coarse) {
		.cell-link {
			display: inline-flex;
			align-items: center;
			min-width: var(--control-height-comfortable);
			min-height: var(--control-height-comfortable);
		}
	}
</style>

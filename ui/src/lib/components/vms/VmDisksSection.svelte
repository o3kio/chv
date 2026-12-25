<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import InventoryTable from '#lib/components/shell/InventoryTable.svelte';
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import { HardDrive, Link2, Plus } from 'lucide-svelte';
	import type { AttachedVolume } from '#lib/bff/types.ts';
	import { healthPresentation } from '#lib/webui/detail-presentation.ts';
	import {
		DISK_SERIAL_GUEST_NOTE,
		diskSerialPresentation,
		evaluateAttachedDiskResize,
		GUEST_FILESYSTEM_GROWTH_NOTE
	} from '#lib/webui/vm-disks.ts';
	import VmAddDiskDialog from './VmAddDiskDialog.svelte';
	import VmAttachDiskDialog from './VmAttachDiskDialog.svelte';
	import VmDetachDiskDialog from './VmDetachDiskDialog.svelte';
	import VmDiskResizeDialog from './VmDiskResizeDialog.svelte';

	interface Props {
		vmId: string;
		vmName?: string;
		nodeId: string;
		volumes?: AttachedVolume[];
		desiredPowerState?: string | null;
		observedPowerState?: string | null;
		powerState?: string | null;
	}

	let {
		vmId,
		vmName = '',
		nodeId,
		volumes = [],
		desiredPowerState = null,
		observedPowerState = null,
		powerState = null
	}: Props = $props();

	const resizeReasonId = $props.id();
	let addOpen = $state(false);
	let attachOpen = $state(false);
	let detachOpen = $state(false);
	let detachVolumeId = $state('');
	let detachVolumeName = $state('');
	let resizeOpen = $state(false);
	let resizeVolumeId = $state('');
	let resizeVolumeName = $state('');
	let resizeCurrentBytes = $state(0);
	let resizeCurrentSize = $state('');
	let resizeExpectedGeneration = $state(0);

	const columns = [
		{ key: 'name', label: 'Volume' },
		{ key: 'size', label: 'Size', align: 'right' as const },
		{ key: 'device_name', label: 'Device' },
		{ key: 'serial', label: 'Serial' },
		{ key: 'health', label: 'Health', align: 'center' as const },
		{ key: 'actions', label: 'Actions', align: 'right' as const }
	];

	const rows = $derived(
		volumes.map((volume) => {
			const health = healthPresentation(volume.health, 'No volume health signal was supplied.');
			const resize = evaluateAttachedDiskResize(volume, {
				desiredPowerState,
				observedPowerState,
				powerState
			});
			return {
				volume_id: volume.volume_id,
				name: volume.name || volume.volume_id || 'Not available',
				size: volume.size || 'Not available',
				device_name: volume.device_name || 'Not observed',
				serial: diskSerialPresentation(volume.serial),
				health: { label: health.value, tone: health.tone },
				resize
			};
		})
	);
	const disabledResizeReasons = $derived(
		rows.filter((row) => !row.resize.enabled).map((row) => ({ id: row.volume_id, reason: row.resize.reason }))
	);

	function openDetach(volumeId: string, fallbackName: string) {
		detachVolumeId = volumeId;
		detachVolumeName = fallbackName;
		detachOpen = true;
	}

	function openResize(row: Record<string, any>) {
		if (!row.resize.enabled) return;
		resizeVolumeId = String(row.volume_id);
		resizeVolumeName = String(row.name);
		resizeCurrentBytes = Number(row.resize.currentBytes);
		resizeCurrentSize = String(row.size);
		resizeExpectedGeneration = Number(row.resize.expectedGeneration);
		resizeOpen = true;
	}
</script>

<SectionCard title="Disks" icon={HardDrive} badgeLabel={String(volumes.length)}>
	{#snippet actions()}
		<Button
			type="button"
			variant="secondary"
			size="sm"
			onclick={() => (attachOpen = true)}
			data-testid="disk-attach-existing"
		>
			<Link2 size={14} />
			Attach existing
		</Button>
		<Button
			type="button"
			variant="primary"
			size="sm"
			onclick={() => (addOpen = true)}
			data-testid="disk-add"
		>
			<Plus size={14} />
			Add disk
		</Button>
	{/snippet}

	{#if volumes.length === 0}
		<p class="empty-hint">No disks are attached to this instance.</p>
	{:else}
		<InventoryTable {columns} {rows}>
			{#snippet cell({ column, row }: { column: any; row: Record<string, any> })}
				{#if column.key === 'name'}
					{#if row.volume_id}
						<a class="cell-link" href={`/volumes/${row.volume_id}`}>{row.name}</a>
					{:else}
						<span class="cell-text">{row.name}</span>
					{/if}
				{:else if column.key === 'serial'}
					{#if row.serial}
						<span class="cell-text" data-testid={`disk-serial-${row.volume_id}`}><code>{row.serial.serial}</code><br />{row.serial.byIdPath}</span>
					{/if}
				{:else if column.key === 'health'}
					<StatusBadge label={row.health.label} tone={row.health.tone} />
				{:else if column.key === 'actions'}
					<div class="row-actions">
						<button
							type="button"
							class="inline-action"
							aria-disabled={row.resize.enabled ? undefined : 'true'}
							aria-describedby={row.resize.enabled ? undefined : resizeReasonId}
							title={row.resize.enabled ? 'Grow this attached disk' : row.resize.reason}
							onclick={() => openResize(row)}
							data-testid={`disk-resize-${row.volume_id}`}
						>
							Resize
						</button>
						<a
							class="cell-link"
							href={`/volumes/${row.volume_id}`}
							aria-label={`Volume page for ${row.name}`}
						>
							Volume page
						</a>
						<button
							type="button"
							class="inline-action"
							onclick={() => openDetach(String(row.volume_id), String(row.name))}
							data-testid={`disk-detach-${row.volume_id}`}
						>
							Detach
						</button>
					</div>
				{:else}
					<span class="cell-text">{row[column.key]}</span>
				{/if}
			{/snippet}
		</InventoryTable>
		{#if disabledResizeReasons.length > 0}
			<div id={resizeReasonId} class="resize-note" data-testid="disk-resize-reason">
				{#each disabledResizeReasons as item (item.id)}
					<p>{item.reason}</p>
				{/each}
			</div>
		{/if}
		<p class="resize-note" data-testid="disk-resize-guest-note">
			{GUEST_FILESYSTEM_GROWTH_NOTE}
		</p>
		<p class="resize-note" data-testid="disk-serial-guest-note">{DISK_SERIAL_GUEST_NOTE}</p>
	{/if}
</SectionCard>

<VmAddDiskDialog bind:open={addOpen} {vmId} {vmName} {nodeId} />
<VmAttachDiskDialog bind:open={attachOpen} {vmId} {vmName} {nodeId} />
<VmDetachDiskDialog
	bind:open={detachOpen}
	{vmId}
	{vmName}
	volumeId={detachVolumeId}
	volumeName={detachVolumeName}
/>
<VmDiskResizeDialog
	bind:open={resizeOpen}
	{vmId}
	{vmName}
	volumeId={resizeVolumeId}
	volumeName={resizeVolumeName}
	currentBytes={resizeCurrentBytes}
	currentSizeLabel={resizeCurrentSize}
	expectedGeneration={resizeExpectedGeneration}
/>

<style>
	.empty-hint {
		margin: 0;
		padding: 1rem 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		text-align: center;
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

	.cell-text {
		color: var(--shell-text-secondary);
	}

	.row-actions {
		display: inline-flex;
		align-items: center;
		justify-content: flex-end;
		gap: 0.5rem;
	}

	.inline-action {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		height: 1.75rem;
		padding: 0 0.5rem;
		font-size: var(--chv-text-xs);
		font-weight: 500;
		color: var(--action-secondary-text);
		background: var(--action-secondary-bg);
		border: 1px solid var(--action-secondary-border);
		border-radius: var(--radius-xs);
		cursor: pointer;
	}

	.inline-action:hover {
		background: var(--action-secondary-bg-hover);
		border-color: var(--action-secondary-border-hover);
	}

	.inline-action:focus-visible {
		outline: 2px solid var(--content-focus);
		outline-offset: 2px;
	}

	.inline-action[aria-disabled='true'] {
		color: var(--content-disabled-text);
		background: var(--content-disabled-bg);
		border-color: var(--content-border);
		cursor: not-allowed;
	}

	.inline-action[aria-disabled='true']:hover {
		background: var(--content-disabled-bg);
		border-color: var(--content-border);
	}

	.resize-note {
		margin: 0.75rem 0 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}

	@media (pointer: coarse) {
		.inline-action {
			min-height: 2.5rem;
			min-width: 2.5rem;
		}
	}

	@media (prefers-reduced-motion: reduce) {
		.inline-action {
			transition: none;
		}
	}
</style>

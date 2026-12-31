<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import InventoryTable from '#lib/components/shell/InventoryTable.svelte';
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import { HardDrive, Link2, Plus } from 'lucide-svelte';
	import type { AttachedVolume } from '#lib/bff/types.ts';
	import { healthPresentation } from '#lib/webui/detail-presentation.ts';
	import {
		diskSerialPresentation,
		evaluateAttachedDiskOnlineResize,
		evaluateAttachedDiskResize,
		formatAttachedDiskQos,
		onlineResizeAffordanceVisible
	} from '#lib/webui/vm-disks.ts';
	import VmDiskGuidance from './VmDiskGuidance.svelte';
	import VmDiskRowActions from './VmDiskRowActions.svelte';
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
	const onlineResizeReasonId = `${resizeReasonId}-online`;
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
	let resizeOnline = $state(false);
	let resizeAttachmentId = $state('');

	const columns = [
		{ key: 'name', label: 'Volume' },
		{ key: 'size', label: 'Size', align: 'right' as const },
		{ key: 'device_name', label: 'Device' },
		{ key: 'serial', label: 'Serial' },
		{ key: 'qos', label: 'QoS' },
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
			const onlineResize = evaluateAttachedDiskOnlineResize(volume);
			return {
				volume_id: volume.volume_id,
				name: volume.name || volume.volume_id || 'Not available',
				size: volume.size || 'Not available',
				device_name: volume.device_name || 'Not observed',
				serial: diskSerialPresentation(volume.serial),
				qos: formatAttachedDiskQos(volume.qos),
				health: { label: health.value, tone: health.tone },
				resize,
				onlineResize,
				onlineVisible: onlineResizeAffordanceVisible(volume)
			};
		})
	);
	const disabledResizeReasons = $derived(
		rows.filter((row) => !row.resize.enabled).map((row) => ({ id: row.volume_id, reason: row.resize.reason }))
	);
	const disabledOnlineResizeReasons = $derived(
		rows
			.filter((row) => row.onlineVisible && !row.onlineResize.enabled)
			.map((row) => ({ id: row.volume_id, reason: row.onlineResize.reason }))
	);

	function openDetach(volumeId: string, fallbackName: string) {
		detachVolumeId = volumeId;
		detachVolumeName = fallbackName;
		detachOpen = true;
	}

	function openResize(row: Record<string, any>) {
		if (!row.resize.enabled) return;
		resizeOnline = false;
		resizeAttachmentId = '';
		resizeVolumeId = String(row.volume_id);
		resizeVolumeName = String(row.name);
		resizeCurrentBytes = Number(row.resize.currentBytes);
		resizeCurrentSize = String(row.size);
		resizeExpectedGeneration = Number(row.resize.expectedGeneration);
		resizeOpen = true;
	}

	function openOnlineResize(row: Record<string, any>) {
		if (!row.onlineResize.enabled || !row.onlineResize.attachmentId) return;
		resizeOnline = true;
		resizeAttachmentId = String(row.onlineResize.attachmentId);
		resizeVolumeId = String(row.volume_id);
		resizeVolumeName = String(row.name);
		resizeCurrentBytes = Number(row.onlineResize.currentBytes);
		resizeCurrentSize = String(row.size);
		resizeExpectedGeneration = Number(row.onlineResize.expectedGeneration);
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
				{:else if column.key === 'qos'}
					<span class="cell-text" data-testid={`disk-qos-${row.volume_id}`}>{row.qos}</span>
				{:else if column.key === 'health'}
					<StatusBadge label={row.health.label} tone={row.health.tone} />
				{:else if column.key === 'actions'}
					<VmDiskRowActions
						{row}
						{resizeReasonId}
						{onlineResizeReasonId}
						onResize={() => openResize(row)}
						onOnlineResize={() => openOnlineResize(row)}
						onDetach={() => openDetach(String(row.volume_id), String(row.name))}
					/>
				{:else}
					<span class="cell-text">{row[column.key]}</span>
				{/if}
			{/snippet}
		</InventoryTable>
		<VmDiskGuidance
			{resizeReasonId}
			{disabledResizeReasons}
			{onlineResizeReasonId}
			{disabledOnlineResizeReasons}
		/>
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
	online={resizeOnline}
	attachmentId={resizeAttachmentId}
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
</style>

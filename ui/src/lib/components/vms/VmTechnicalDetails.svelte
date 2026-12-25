<script lang="ts">
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import ExpertDisclosure from '#lib/components/shell/ExpertDisclosure.svelte';
	import CopyableId from '#lib/components/shell/CopyableId.svelte';
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import type { AttachedNic, AttachedVolume, RelatedTask } from '#lib/bff/types.ts';
	import { sanitizeDiagnosticText } from '#lib/webui/task-detail.ts';
	import {
		formatInterfaceAddresses,
		recordedFailures,
		sourceExplanation,
		valueOrNotAvailable
	} from '#lib/webui/detail-presentation.ts';
	import { getTaskStatusMeta } from '#lib/webui/tasks.ts';
	import { diskSerialPresentation } from '#lib/webui/vm-disks.ts';

	interface Props {
		vmId?: string;
		nodeId?: string;
		name?: string;
	powerState?: string;
		powerStateSource?: string;
		volumes?: AttachedVolume[];
		nics?: AttachedNic[];
		recentTasks?: RelatedTask[];
		snapshotCount?: number;
		platformUuid?: string | null;
	}

	let {
		vmId = '',
		nodeId = '',
		name = '',
		powerState = '',
		powerStateSource = '',
		volumes = [],
		nics = [],
		recentTasks = [],
		snapshotCount = 0,
		platformUuid = null
	}: Props = $props();

	const failedTasks = $derived(
		recordedFailures(recentTasks).map((task) => ({
			...task,
			error_code: sanitizeDiagnosticText(task.error_code),
			error_message: sanitizeDiagnosticText(task.error_message)
		}))
	);
	const host = $derived(
		valueOrNotAvailable(nodeId, 'Host placement was not supplied for this instance.')
	);
	const instanceId = $derived(valueOrNotAvailable(vmId, 'Instance ID was not supplied.'));
	const guestPlatformUuid = $derived(
		valueOrNotAvailable(
			platformUuid ?? undefined,
			'No guest platform UUID was reported by the control plane.'
		)
	);
	const expertProps = $derived([
		{ label: 'Display name', value: name || 'Not available' },
		{ label: 'Stable instance ID', ...instanceId, ...(vmId ? { copyLabel: 'Instance ID' } : {}) },
		{
			label: 'Guest platform UUID',
			...guestPlatformUuid,
			...(platformUuid ? { copyLabel: 'Platform UUID' } : {})
		},
		{
			label: 'Stable host ID',
			...host,
			...(nodeId ? { href: `/nodes/${nodeId}`, copyLabel: 'Host ID' } : {})
		},
		{
			label: 'Control-plane reported state',
			value: powerState || 'Not available',
			subtext: sourceExplanation(powerStateSource)
		},
		{
			label: 'State source',
			value: powerStateSource || 'Not available',
			subtext: sourceExplanation(powerStateSource)
		},
		{ label: 'Observation freshness', value: 'Not available', subtext: 'Instance detail does not include an observation timestamp; freshness cannot be computed from fetch time.' },
		{ label: 'Snapshots recorded', value: String(snapshotCount) }
	]);
</script>

<ExpertDisclosure
	title="Technical details"
	description="Stable identifiers, attachments and interface details supplied by the control plane. Missing fields stay explicit."
>
	<PropertyGrid properties={expertProps} columns={2} />
	{#if volumes.length > 0}
		<div class="expert-list" data-testid="expert-volumes">
			<h4>Volume attachments</h4>
			{#each volumes as volume (volume.volume_id)}
				{@const serial = diskSerialPresentation(volume.serial)}
				<div class="expert-row">
					{#if volume.volume_id}
						<a href={`/volumes/${volume.volume_id}`}>{volume.name || volume.volume_id}</a>
						<CopyableId value={volume.volume_id} label="Volume ID" />
					{:else}
						<span>Volume not available</span>
					{/if}
					<span>
						{volume.device_name ? `Device ${volume.device_name}` : 'Device not observed'}
						{volume.read_only ? ' · read only' : ''}
					</span>
					{#if serial}
						<span data-testid={`expert-volume-serial-${volume.volume_id}`}>
							Serial <code>{serial.serial}</code> ({serial.byIdPath})
						</span>
					{/if}
				</div>
			{/each}
		</div>
	{/if}
	{#if nics.length > 0}
		<div class="expert-list" data-testid="expert-nics">
			<h4>Network interfaces</h4>
			{#each nics as nic (nic.nic_id || `${nic.network_id}-${nic.mac_address}`)}
				<div class="expert-row">
					{#if nic.network_id}
						<a href={`/networks/${nic.network_id}`}>{nic.network_name || nic.network_id}</a>
					{:else}
						<span>{nic.network_name || 'Network not available'}</span>
					{/if}
					{#if nic.nic_id}
						<CopyableId value={nic.nic_id} label="NIC ID" />
					{:else}
						<span>NIC ID not available</span>
					{/if}
					<span>{formatInterfaceAddresses(nic).value}</span>
				</div>
			{/each}
		</div>
	{/if}
	{#if failedTasks.length > 0}
		<div class="expert-list" data-testid="recorded-failures">
			<h4>Recorded failures</h4>
			{#each failedTasks as task (task.task_id)}
				{@const statusMeta = getTaskStatusMeta(task.status)}
				<div class="expert-row expert-row--failure">
					<span>{task.summary || task.operation}</span>
					<StatusBadge
						label={statusMeta.label}
						tone={statusMeta.tone}
						domain="task"
						value={task.status}
						domainLabelOverride={statusMeta.label}
					/>
					{#if task.error_code}<code>{task.error_code}</code>{/if}
					{#if task.error_message}<span>{task.error_message}</span>{/if}
				</div>
			{/each}
		</div>
	{/if}
</ExpertDisclosure>

<style>
	.expert-list {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
		min-width: 0;
	}

	.expert-list h4 {
		margin: 0;
		font-size: var(--chv-text-xs);
		text-transform: uppercase;
		letter-spacing: 0.05em;
		color: var(--shell-text-muted);
	}

	.expert-row {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.45rem;
		min-width: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
		overflow-wrap: anywhere;
	}

	.expert-row a {
		color: var(--shell-text);
		font-weight: 600;
	}

	.expert-row--failure {
		padding-top: 0.35rem;
		border-top: 1px solid var(--shell-line);
	}

	@media (pointer: coarse) {
		.expert-row a {
			display: inline-flex;
			align-items: center;
			min-width: var(--control-height-comfortable);
			min-height: var(--control-height-comfortable);
		}
	}
</style>

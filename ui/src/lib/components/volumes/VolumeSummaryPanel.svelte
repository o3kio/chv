<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import CopyableId from '#lib/components/shell/CopyableId.svelte';
	import VolumeTechnicalDetails from './VolumeTechnicalDetails.svelte';
	import type { VolumeDetailModel } from '#lib/webui/volume-detail-model.ts';
	import { buildVolumeDetailView } from '#lib/webui/volume-detail-view.ts';
	import {
		activeOperationFromTasks,
		notObserved,
		valueOrNotAvailable
	} from '#lib/webui/detail-presentation.ts';
	import { Activity, Box, Database } from 'lucide-svelte';

	interface Props {
		detail: VolumeDetailModel;
	}

	let { detail }: Props = $props();

	const view = $derived(
		buildVolumeDetailView(detail.summary, detail.configuration, detail.recent_tasks)
	);
	const activeOperation = $derived(activeOperationFromTasks(detail.recent_tasks));
	const volumeId = $derived(
		valueOrNotAvailable(
			detail.summary.volume_id,
			'The volume detail endpoint did not supply a volume ID.'
		)
	);
	const summaryProps = $derived([
		{
			label: 'Volume',
			value: detail.summary.name || 'Not available',
			...(detail.summary.name ? {} : { subtext: 'Volume name was not supplied.' })
		},
		{
			label: 'Stable volume ID',
			...volumeId,
			...(detail.summary.volume_id ? { copyLabel: 'Volume ID' } : {})
		},
		{
			label: 'Active operation',
			value: activeOperation.value,
			subtext: activeOperation.subtext
		},
		{
			label: 'Freshness',
			...notObserved(
				'Volume detail does not include an observation timestamp; no freshness age can be derived.'
			)
		},
		...view.postureProps,
		...view.attachmentProps
	]);
</script>

<SectionCard title="Volume summary" icon={Database}>
	<PropertyGrid properties={summaryProps} columns={3} />
</SectionCard>
<VolumeTechnicalDetails {detail} />
<SectionCard title="Attachment" icon={Box}>
	{#if !detail.summary.attached_vm_id && !detail.summary.attached_vm_name}
		<p class="empty-hint">This volume is not attached to an instance.</p>
	{:else}
		<div class="attachment-info">
			<p>
				Attached to
				<strong>
					{#if detail.summary.attached_vm_id}
						<a class="cell-link" href={`/vms/${detail.summary.attached_vm_id}`}>
							{detail.summary.attached_vm_name || detail.summary.attached_vm_id}
						</a>
					{:else}
						{detail.summary.attached_vm_name}
					{/if}
				</strong>
				{#if detail.summary.attached_vm_id}
					<CopyableId value={detail.summary.attached_vm_id} label="Instance ID" />
				{/if}
				{#if detail.summary.device_name}
					as <code>{detail.summary.device_name}</code>
				{:else}
					with no device assignment reported.
				{/if}
			</p>
			{#if detail.summary.attached_vm_id}
				<a href={`/vms/${detail.summary.attached_vm_id}`} class="instance-link">
					View instance
				</a>
			{/if}
		</div>
	{/if}
</SectionCard>
<SectionCard title="Recent activity" icon={Activity}>
	<p class="activity-note">
		<span>Last operation:</span>
		{detail.summary.last_task || 'Not observed'}
		{#if !detail.summary.last_task}
			— the volume detail endpoint did not supply a last task label.
		{/if}
	</p>
	<p class="activity-link"><a href="?tab=tasks">Open Tasks tab</a></p>
</SectionCard>

<style>
	.empty-hint {
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		text-align: center;
		padding: 1rem 0;
		margin: 0;
	}

	.attachment-info {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.attachment-info p {
		margin: 0;
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.35rem;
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

	.instance-link,
	.activity-link a {
		color: var(--shell-accent);
		font-size: var(--chv-text-xs);
		font-weight: 600;
	}

	.activity-note {
		margin: 0;
		font-size: var(--chv-text-sm);
		color: var(--shell-text-secondary);
	}

	.activity-link {
		margin: 0.6rem 0 0;
	}
</style>

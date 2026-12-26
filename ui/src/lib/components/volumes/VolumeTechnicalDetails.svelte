<script lang="ts">
	import ExpertDisclosure from '#lib/components/shell/ExpertDisclosure.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import type { VolumeDetailModel } from '#lib/webui/volume-detail-model.ts';
	import type { RelatedTask } from '#lib/bff/types.ts';
	import { sanitizeDiagnosticText } from '#lib/webui/task-detail.ts';
	import { formatDiskQos } from '#lib/webui/disk-qos.ts';
	import {
		notAvailable,
		notObserved,
		readOnlyPresentation,
		recordedFailures,
		taskStatusTone,
		valueOrNotAvailable
	} from '#lib/webui/detail-presentation.ts';

	interface Props {
		detail: VolumeDetailModel;
	}

	let { detail }: Props = $props();

	const summary = $derived(detail.summary);
	const failures = $derived(
		recordedFailures<RelatedTask>(detail.recent_tasks).map((task) => ({
			...task,
			error_code: sanitizeDiagnosticText(task.error_code),
			error_message: sanitizeDiagnosticText(task.error_message)
		}))
	);
	const readOnly = $derived(readOnlyPresentation(summary.read_only));

	const technicalProps = $derived([
		{
			label: 'Stable volume ID',
			...valueOrNotAvailable(summary.volume_id, 'Volume ID was not supplied.'),
			...(summary.volume_id ? { copyLabel: 'Volume ID' } : {})
		},
		{
			label: 'Backend class (storage class)',
			...valueOrNotAvailable(
				summary.storage_class,
				'Storage class was not supplied by the control plane.'
			)
		},
		{
			label: 'Volume kind',
			...valueOrNotAvailable(summary.volume_kind, 'Volume kind was not supplied by the control plane.')
		},
		{
			label: 'Device assignment',
			value: summary.device_name?.trim() || 'Not observed',
			...(summary.device_name?.trim()
				? {}
				: {
						subtext: summary.attached_vm_id
							? 'No device was reported for the current attachment.'
							: 'No device assignment exists while the volume is unattached.'
					})
		},
		{ label: 'Read only', ...readOnly },
		{
			label: 'Disk QoS',
			value: formatDiskQos(summary.qos),
			subtext:
				'Cloud Hypervisor per-disk token buckets; changes for an attached disk apply only after detach/re-attach or VM recreation/new attachment (not live).'
		},
		{
			label: 'Desired generation',
			value: Number.isFinite(summary.desired_generation)
				? String(summary.desired_generation)
				: 'Not available',
			subtext: 'Generation observed by this detail view (optimistic delete guard).'
		},
		{
			label: 'State source',
			...notObserved(
				'The volume detail endpoint does not supply a separate observation source or timestamp.'
			)
		},
		{
			label: 'Freshness',
			...notObserved('No observation timestamp accompanies the volume detail payload.')
		},
		...(summary.attached_vm_id
			? [
					{
						label: 'Attached instance ID',
						value: summary.attached_vm_id,
						href: `/vms/${summary.attached_vm_id}`,
						copyLabel: 'Instance ID'
					}
				]
			: [
					{
						label: 'Attached instance ID',
						...notAvailable('No instance attachment is reported for this volume.')
					}
				])
	]);
</script>

<ExpertDisclosure
	title="Technical details"
	description="Stable identifiers, backend class, device and generation supplied by the control plane."
>
	<PropertyGrid properties={technicalProps} columns={2} />
	{#if failures.length > 0}
		<div class="failures" data-testid="recorded-failures">
			<h4>Recorded failures</h4>
			{#each failures as task (task.task_id)}
				<div class="failure-row">
					<span>{task.summary || task.operation}</span>
					<StatusBadge label={task.status} tone={taskStatusTone(task.status)} />
					{#if task.error_code}<code>{task.error_code}</code>{/if}
					{#if task.error_message}<span>{task.error_message}</span>{/if}
				</div>
			{/each}
		</div>
	{/if}
</ExpertDisclosure>

<style>
	.failures {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
	}

	.failures h4 {
		margin: 0;
		font-size: var(--chv-text-xs);
		text-transform: uppercase;
		letter-spacing: 0.05em;
		color: var(--shell-text-muted);
	}

	.failure-row {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.45rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
		overflow-wrap: anywhere;
	}
</style>

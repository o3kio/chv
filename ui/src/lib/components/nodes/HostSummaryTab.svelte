<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import HostInstancesTable from './HostInstancesTable.svelte';
	import HostTechnicalDetails from './HostTechnicalDetails.svelte';
	import { Activity, Box } from 'lucide-svelte';
	import type { NodeDetailModel } from '#lib/webui/node-detail-model.ts';
	import {
		formatBytes,
		healthPresentation,
		activeOperationFromTasks,
		maintenancePresentation,
		valueOrNotAvailable
	} from '#lib/webui/detail-presentation.ts';
	import {
		nodeObservationFromPlacement,
		nodeObservationLabel,
		nodeObservationStateLabel
	} from '#lib/webui/node-state.ts';

	interface Props {
		detail: NodeDetailModel;
		nowMs: number;
		receivedAtMs: number | null;
	}

	let { detail, nowMs, receivedAtMs }: Props = $props();

	const summary = $derived(detail.summary);
	const observation = $derived(
		nodeObservationFromPlacement(summary.placement, nowMs, receivedAtMs)
	);
	const health = $derived(
		healthPresentation(
			summary.health,
			'No health signal was supplied; health is not inferred from lifecycle state.'
		)
	);
	const activeOperation = $derived(activeOperationFromTasks(detail.recent_tasks));
	const hostId = $derived(valueOrNotAvailable(summary.node_id, 'Host ID was not supplied.'));
	const host = $derived({
		label: 'Host',
		value: hostId.value,
		...(summary.node_id
			? { href: `/nodes/${summary.node_id}`, copyLabel: 'Host ID' }
			: { subtext: hostId.subtext })
	});
	const placement = $derived(summary.placement);
	const maintenance = $derived(maintenancePresentation(summary.maintenance));

	const postureProps = $derived.by(() => {
		const properties: Array<Record<string, unknown>> = [
			host,
			{ label: 'Cluster', ...valueOrNotAvailable(summary.cluster, 'Cluster membership was not supplied.') },
			{
				label: 'Lifecycle state',
				value: summary.state || 'Not observed',
				subtext: summary.state ? 'Reported host lifecycle state.' : 'No lifecycle state was reported.'
			},
			{
				label: 'Health',
				value: health.value,
				tone: health.rowTone,
				subtext: health.subtext ?? 'Reported health signal; never inferred from lifecycle state.'
			},
			{
				label: 'Last observed',
				value: nodeObservationLabel(summary.placement, nowMs, receivedAtMs),
				subtext: 'Derived from supplied observation ages; fetch time is not substituted.'
			},
			{
				label: 'Observation state',
				value: nodeObservationStateLabel(summary.placement, nowMs, receivedAtMs),
				subtext: observation.stale
					? 'Agent observation is stale; lifecycle authority is unchanged.'
					: 'Observation freshness supplied by placement metadata.'
			},
			{
				label: 'Scheduling',
				value:
					typeof summary.scheduling === 'boolean'
						? summary.scheduling
							? 'Enabled'
							: 'Paused'
						: 'Not available',
				subtext:
					typeof summary.scheduling === 'boolean'
						? 'Placement scheduling flag reported for this host.'
						: 'The host detail endpoint did not report a scheduling flag.'
			},
			{
				label: 'Maintenance',
				...maintenance
			},
			{
				label: 'Active operation',
				value: activeOperation.value,
				subtext: activeOperation.subtext
			},
			{
				label: 'Observation source',
				value: observation.source ?? 'Not available',
				subtext:
					observation.source ??
					'No observation source was returned by the host detail endpoint.'
			}
		];

		properties.push(
			{ label: 'CPU capacity', value: summary.cpu || 'Not available' },
			{
				label: 'CPU allocation',
				value: placement
					? `${placement.cpu_committed} allocated · ${placement.cpu_free} free of ${placement.cpu_threads} threads`
					: 'Not available',
				subtext: placement
					? 'Allocation from placement projection; utilization is under Monitoring.'
					: 'No placement allocation metadata was supplied.'
			},
			{ label: 'Memory capacity', value: summary.memory || 'Not available' },
			{
				label: 'Memory allocation',
				value: placement
					? `${formatBytes(placement.memory_committed)} allocated · ${formatBytes(placement.memory_free)} free of ${formatBytes(placement.memory_bytes)}`
					: 'Not available',
				subtext: placement
					? 'Allocation from placement projection; utilization is under Monitoring.'
					: 'No placement allocation metadata was supplied.'
			},
			{
				label: 'Storage capacity',
				...valueOrNotAvailable(summary.storage, 'Storage capacity was not supplied by the host agent.')
			},
			{
				label: 'Network',
				...valueOrNotAvailable(summary.network, 'Network capacity was not supplied by the host agent.')
			}
		);
		return properties;
	});
</script>

<SectionCard title="Host summary" icon={Activity}>
	<PropertyGrid properties={postureProps as any} columns={3} />
</SectionCard>

<HostTechnicalDetails
	summary={summary}
	tasks={detail.recent_tasks}
	{nowMs}
	{receivedAtMs}
/>

<SectionCard title="Instances on this host" icon={Box} badgeLabel={String(detail.hosted_vms.length)}>
	<p class="relationship-note">
		Volumes and networks are attached to instances. Open a hosted instance below to inspect and
		navigate its attached volumes and networks.
	</p>
	<HostInstancesTable vms={detail.hosted_vms} />
</SectionCard>

<style>
	.relationship-note {
		margin: 0 0 0.65rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		line-height: 1.5;
	}
</style>

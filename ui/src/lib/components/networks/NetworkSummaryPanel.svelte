<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import NetworkAttachedInstancesTable from './NetworkAttachedInstancesTable.svelte';
	import NetworkTechnicalDetails from './NetworkTechnicalDetails.svelte';
	import type { NetworkDetailModel } from '#lib/webui/network-detail-model.ts';
	import {
		healthPresentation,
		notAvailable,
		notObserved,
		valueOrNotAvailable
	} from '#lib/webui/detail-presentation.ts';
	import { networkExposureTone } from '#lib/webui/network-detail-view.ts';
	import { Activity, Box } from 'lucide-svelte';

	interface Props {
		detail: NetworkDetailModel;
	}

	let { detail }: Props = $props();

	const health = $derived(
		healthPresentation(
			detail.health,
			'No network health signal was supplied; health is not inferred from exposure or attachment state.'
		)
	);

	const activeOperationHonest = $derived.by(() => {
		if (!detail.last_task) {
			return notAvailable(
				'The network detail endpoint did not supply a task label or task state.'
			);
		}
		return {
			value: 'Not available',
			subtext: `The network detail endpoint supplies only the last task label ("${detail.last_task}"), not live task state.`
		};
	});

	const summaryProps = $derived([
		{
			label: 'Network',
			value: detail.name || 'Not available',
			...(detail.name ? {} : { subtext: 'Network name was not supplied.' })
		},
		{
			label: 'Stable network ID',
			...valueOrNotAvailable(detail.network_id, 'Network ID was not supplied.'),
			...(detail.network_id ? { copyLabel: 'Network ID' } : {})
		},
		{
			label: 'Scope',
			...valueOrNotAvailable(detail.scope, 'Network scope was not supplied by the control plane.')
		},
		{
			label: 'Health',
			value: health.value,
			tone: health.rowTone,
			subtext: health.subtext ?? 'Reported health signal; never inferred from lifecycle or exposure.'
		},
		{
			label: 'Exposure',
			value: detail.exposure || 'Not available',
			tone:
				networkExposureTone(detail.exposure) === 'healthy' ||
				networkExposureTone(detail.exposure) === 'unknown'
					? ('neutral' as const)
					: ('warning' as const)
		},
		{
			label: 'Desired state',
			...notAvailable(
				'Network detail does not report a separate control-plane desired network state.'
			)
		},
		{
			label: 'Observed state',
			...notObserved(
				'No agent observation of network runtime state was supplied by the detail endpoint.'
			)
		},
		{
			label: 'Freshness',
			...notObserved(
				'Network detail does not include an observation timestamp; freshness cannot be computed.'
			)
		},
		{
			label: 'Active operation',
			...activeOperationHonest,
			subtext: `${activeOperationHonest.subtext} Last reported task label: ${detail.last_task || 'Not observed'}.`
		},
		{
			label: 'CIDR',
			...valueOrNotAvailable(detail.cidr, 'CIDR was not supplied for this network.')
		},
		{
			label: 'Gateway',
			...valueOrNotAvailable(detail.gateway, 'Gateway address was not supplied for this network.')
		},
		{
			label: 'Attached instances',
			value: String(detail.attached_vms.length),
			href: '?tab=instances',
			subtext: 'Open the Instances tab for direct links to each attached instance.'
		}
	]);
</script>

<SectionCard title="Network summary" icon={Activity}>
	<PropertyGrid properties={summaryProps} columns={3} />
</SectionCard>
<NetworkTechnicalDetails {detail} />
<SectionCard title="Attached instances" icon={Box} badgeLabel={String(detail.attached_vms.length)}>
	<NetworkAttachedInstancesTable {detail} />
</SectionCard>

<script lang="ts">
	import ExpertDisclosure from '#lib/components/shell/ExpertDisclosure.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import type { NetworkDetailModel } from '#lib/webui/network-detail-model.ts';
	import { networkAlertsPresentation } from '#lib/webui/network-detail-view.ts';
	import {
		notObserved,
		valueOrNotAvailable,
		valueOrNotObserved
	} from '#lib/webui/detail-presentation.ts';

	interface Props {
		detail: NetworkDetailModel;
	}

	let { detail }: Props = $props();

	const alerts = $derived(networkAlertsPresentation(detail.alerts));
	const technicalProps = $derived([
		{
			label: 'Stable network ID',
			...valueOrNotAvailable(detail.network_id, 'Network ID was not supplied.'),
			...(detail.network_id ? { copyLabel: 'Network ID' } : {})
		},
		{
			label: 'Backend / bridge class',
			...valueOrNotAvailable(
				detail.network_class || detail.bridge_name || detail.bridge,
				'The network detail endpoint did not supply a network class or bridge name.'
			)
		},
		{
			label: 'L2 segment',
			...valueOrNotObserved(detail.l2_segment_id, 'No L2 segment identifier was supplied.')
		},
		{
			label: 'Uplink',
			...valueOrNotObserved(
				detail.uplink || detail.uplink_iface,
				'No uplink device or interface was supplied.'
			)
		},
		{
			label: 'State source',
			...notObserved('The network detail endpoint does not supply an observation source.')
		},
		{
			label: 'Freshness',
			...notObserved('No observation timestamp accompanies the network detail payload.')
		},
		{
			label: 'Alert count',
			...alerts
		}
	]);
</script>

<ExpertDisclosure
	title="Technical details"
	description="Stable identifiers, backend class, L2/L3 fields and observation metadata supplied by the control plane."
>
	<PropertyGrid properties={technicalProps} columns={2} />
</ExpertDisclosure>

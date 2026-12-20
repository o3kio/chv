<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import NetworkTechnicalDetails from './NetworkTechnicalDetails.svelte';
	import type { NetworkDetailModel } from '#lib/webui/network-detail-model.ts';
	import {
		valueOrNotAvailable,
		valueOrNotObserved
	} from '#lib/webui/detail-presentation.ts';
	import { networkAccessMode } from '#lib/webui/network-detail-view.ts';
	import { Info } from 'lucide-svelte';

	interface Props {
		detail: NetworkDetailModel;
	}

	let { detail }: Props = $props();

	function createdAtPresentation(value: string): { value: string; subtext?: string } {
		if (!value?.trim()) {
			return { value: 'Not available', subtext: 'Creation time was not supplied.' };
		}
		const parsed = new Date(value);
		if (Number.isNaN(parsed.getTime())) {
			return {
				value: 'Not available',
				subtext: 'The supplied creation time was not a recognizable timestamp.'
			};
		}
		return { value: parsed.toLocaleString() };
	}

	const accessMode = $derived(networkAccessMode(detail));

	const configProps = $derived([
		{
			label: 'Network ID',
			...valueOrNotAvailable(detail.network_id, 'Network ID was not supplied.'),
			...(detail.network_id ? { copyLabel: 'Network ID' } : {})
		},
		{ label: 'Name', ...valueOrNotAvailable(detail.name, 'Network name was not supplied.') },
		{
			label: 'Network class',
			...valueOrNotAvailable(detail.network_class, 'Network class was not supplied.')
		},
		{ label: 'Scope', ...valueOrNotAvailable(detail.scope, 'Network scope was not supplied.') },
		{
			label: 'Active policy',
			...valueOrNotAvailable(detail.policy, 'Network policy was not supplied.')
		},
		{ label: 'Exposure', ...valueOrNotAvailable(detail.exposure, 'Exposure was not supplied.') },
		{ label: 'CIDR', ...valueOrNotAvailable(detail.cidr, 'CIDR was not supplied.') },
		{ label: 'Gateway', ...valueOrNotAvailable(detail.gateway, 'Gateway was not supplied.') },
		{ label: 'DHCP', value: detail.dhcp_enabled ? 'Enabled' : 'Disabled' },
		{
			label: 'IPAM mode',
			...valueOrNotAvailable(detail.ipam_mode, 'IPAM mode was not supplied.')
		},
		{ label: 'DHCP mode', ...valueOrNotAvailable(detail.dhcp_mode, 'DHCP mode was not supplied.') },
		{ label: 'Access mode', ...accessMode },
		{
			label: 'VLAN',
			value: detail.vlan_id != null ? String(detail.vlan_id) : 'Untagged',
			subtext: detail.vlan_id != null ? 'Tagged VLAN ID.' : 'No VLAN tag was supplied.'
		},
		{
			label: 'Uplink interface',
			...valueOrNotObserved(detail.uplink_iface, 'No uplink interface was supplied.')
		},
		{ label: 'Uplink', ...valueOrNotObserved(detail.uplink, 'No uplink was supplied.') },
		{
			label: 'L2 segment',
			...valueOrNotObserved(detail.l2_segment_id, 'No L2 segment was supplied.')
		},
		{
			label: 'MTU',
			...(detail.mtu != null
				? { value: String(detail.mtu) }
				: { value: 'Not available', subtext: 'MTU was not supplied for this network.' })
		},
		{ label: 'Role', ...valueOrNotAvailable(detail.role, 'Network role was not supplied.') },
		{ label: 'Untagged', value: detail.untagged ? 'Yes' : 'No' },
		{ label: 'Migratable', value: detail.migratable ? 'Yes' : 'No' },
		{ label: 'Default network', value: detail.is_default ? 'Yes' : 'No' },
		{
			label: 'Created',
			...createdAtPresentation(detail.created_at)
		}
	]);
</script>

<SectionCard title="Network configuration" icon={Info}>
	<PropertyGrid properties={configProps} columns={2} />
</SectionCard>
<NetworkTechnicalDetails {detail} />

<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import { AlertTriangle, Cable, Network } from 'lucide-svelte';
	import type { NetworkDetailModel } from '#lib/webui/network-detail-model.ts';
	import {
		networkAccessMode,
		networkAddressingPresentation
	} from '#lib/webui/network-detail-view.ts';
	import {
		notObserved,
		valueOrNotAvailable,
		valueOrNotObserved
	} from '#lib/webui/detail-presentation.ts';

	interface Props {
		detail: NetworkDetailModel;
	}

	let { detail }: Props = $props();

	const accessMode = $derived(networkAccessMode(detail));
	const addressing = $derived(networkAddressingPresentation(detail.ipam_mode));

	const l3Props = $derived([
		{
			label: 'Subnet ID',
			...valueOrNotAvailable(detail.network_id, 'Network ID was not supplied.'),
			...(detail.network_id ? { copyLabel: 'Network ID' } : {})
		},
		{ label: 'Gateway IP', ...valueOrNotAvailable(detail.gateway, 'Gateway address was not supplied.') },
		{ label: 'CIDR', ...valueOrNotAvailable(detail.cidr, 'CIDR was not supplied.') },
		{ label: 'DHCP', value: detail.dhcp_enabled ? 'Enabled' : 'Disabled' },
		{
			label: 'DHCP mode',
			...valueOrNotAvailable(detail.dhcp_mode, 'DHCP mode was not supplied.')
		},
		{ label: 'IPAM Mode', ...valueOrNotAvailable(detail.ipam_mode, 'IPAM mode was not supplied.') },
		{ label: 'Instance addressing', value: addressing.label }
	]);

	const l2Props = $derived([
		{ label: 'Access Mode', ...accessMode },
		{
			label: 'VLAN',
			value: detail.vlan_id != null ? String(detail.vlan_id) : 'Untagged'
		},
		{
			label: 'Uplink interface',
			...valueOrNotObserved(detail.uplink_iface, 'No uplink interface was supplied.')
		},
		{
			label: 'Uplink',
			...valueOrNotObserved(detail.uplink, 'No uplink was supplied.')
		},
		{
			label: 'L2 Segment',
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
		{
			label: 'Bridge / class',
			...valueOrNotAvailable(
				detail.bridge_name || detail.bridge || detail.network_class,
				'No bridge name or network class was supplied.'
			)
		}
	]);
</script>

<aside class="detail-side-span support-area" aria-label="Network details">
	<SectionCard title="IP configuration (L3)" icon={Network}>
		<PropertyGrid columns={1} properties={l3Props} />
	</SectionCard>

	<SectionCard title="Link access (L2)" icon={Cable}>
		<PropertyGrid columns={1} properties={l2Props} />
	</SectionCard>

	<SectionCard title="Public exposure" icon={AlertTriangle}>
		{#if detail.exposure === 'public'}
			<div class="alert-box tone-warning">
				<span class="alert-label">Public exposure enabled</span>
				<p class="alert-desc">
					This network is reachable from external gateways. Ensure security policies are
					restricted.
				</p>
			</div>
		{:else if detail.exposure === 'private'}
			<p class="empty-hint">This network is private. Only peered cloud traffic is allowed.</p>
		{:else if detail.exposure === 'nat'}
			<p class="empty-hint">This network uses NAT exposure. External reachability is mediated.</p>
		{:else}
			<p class="empty-hint">
				{notObserved('Exposure was not reported for this network.').value} — exposure was not
				supplied by the control plane.
			</p>
		{/if}
	</SectionCard>
</aside>

<style>
	.support-area {
		display: flex;
		flex-direction: column;
		gap: 1rem;
		min-width: 0;
	}

	.empty-hint {
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		padding: 0.25rem 0;
		margin: 0;
	}

	.alert-box {
		padding: 0.75rem;
		border-radius: 0.25rem;
		background: var(--color-warning-light);
		border: 1px solid var(--color-warning-dark);
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}

	.alert-label {
		font-weight: 700;
		font-size: var(--chv-text-xs);
		color: var(--color-warning-dark);
	}

	.alert-desc {
		font-size: var(--chv-text-xs);
		color: var(--color-warning-dark);
		margin: 0;
	}
</style>

<script lang="ts">
	import FormField from '#lib/components/shared/FormField.svelte';
	import Input from '#lib/components/primitives/TextInput.svelte';
	import Select from '#lib/components/primitives/Select.svelte';
	import type { DhcpMode, NetworkRole } from '#lib/bff/types.ts';
	import { validateDhcpCompatibility, type AccessMode } from './networkForm.ts';

	interface Props {
		accessMode: AccessMode;
		vlanId: string;
		uplink: string;
		mtu: string;
		dhcpMode: DhcpMode;
		l2Segment: string;
		migratable: boolean;
		untagged: boolean;
		role: NetworkRole;
		disabled?: boolean;
		identityDisabled?: boolean;
		/** Edit mode: the stored segment is NULL, so the BFF accepts a first set. */
		l2SegmentEditable?: boolean;
		vlanError?: string;
		uplinkError?: string;
		mtuError?: string;
		segmentError?: string;
		onVlanBlur?: () => void;
		onUplinkBlur?: () => void;
		onMtuBlur?: () => void;
		onSegmentBlur?: () => void;
	}

	let {
		accessMode = $bindable('bridge'),
		vlanId = $bindable(''),
		uplink = $bindable(''),
		mtu = $bindable('1500'),
		dhcpMode = $bindable('external'),
		l2Segment = $bindable(''),
		migratable = $bindable(false),
		untagged = $bindable(false),
		role = $bindable('tenant'),
		disabled = false,
		identityDisabled = false,
		l2SegmentEditable = false,
		vlanError = '',
		uplinkError = '',
		mtuError = '',
		segmentError = '',
		onVlanBlur,
		onUplinkBlur,
		onMtuBlur,
		onSegmentBlur
	}: Props = $props();

	const accessModeOptions = [
		{ value: 'bridge', label: 'Host-local bridge' },
		{ value: 'tagged', label: 'Tagged VLAN' },
		{ value: 'untagged', label: 'Untagged uplink' }
	];

	const dhcpOptions = [
		{ value: 'external', label: 'External DHCP' },
		{ value: 'chv', label: 'CHV DHCP' },
		{ value: 'none', label: 'No DHCP' }
	];

	const roleOptions = [
		{ value: 'tenant', label: 'Tenant' },
		{ value: 'management', label: 'Management' },
		{ value: 'migration', label: 'Migration' },
		{ value: 'storage', label: 'Storage' }
	];

	const accessModeDisabled = $derived(disabled || identityDisabled);
	const l2Visible = $derived(accessMode !== 'bridge');
	const tagged = $derived(accessMode === 'tagged');
	const dhcpCompatibilityError = $derived(
		accessMode === 'bridge' ? '' : validateDhcpCompatibility(dhcpMode, migratable, l2Segment)
	);

	$effect(() => {
		untagged = accessMode === 'untagged';
	});
</script>

<FormField
	label="Access Mode"
	helper="Host-local networks keep the legacy bridge. Tagged and untagged access networks require the VLAN feature gate."
	labelFor="network-access-mode"
>
	<Select
		id="network-access-mode"
		bind:value={accessMode}
		options={accessModeOptions}
		disabled={accessModeDisabled}
	/>
</FormField>

{#if l2Visible}
	{#if tagged}
		<FormField label="VLAN ID" error={vlanError} required labelFor="network-vlan-id">
			<Input
				id="network-vlan-id"
				bind:value={vlanId}
				type="text"
				inputmode="numeric"
				placeholder="100"
				disabled={disabled || identityDisabled}
				onblur={onVlanBlur}
			/>
		</FormField>
	{/if}

	<FormField
		label="Uplink Interface"
		error={uplinkError}
		helper="Physical or bond interface declared in nwd's [network.uplinks]."
		required
		labelFor="network-uplink"
	>
		<Input
			id="network-uplink"
			bind:value={uplink}
			placeholder="eno1"
			disabled={disabled || identityDisabled}
			onblur={onUplinkBlur}
		/>
	</FormField>

	<FormField label="MTU" error={mtuError} helper="Allowed range 1280 to 9000." labelFor="network-mtu">
		<Input
			id="network-mtu"
			bind:value={mtu}
			type="text"
			inputmode="numeric"
			placeholder="1500"
			disabled={disabled}
			onblur={onMtuBlur}
		/>
	</FormField>

	<FormField
		label="DHCP Mode"
		error={dhcpCompatibilityError}
		helper="CHV DHCP is single-host only; use external or none for a segment."
		labelFor="network-dhcp-mode"
	>
		<Select
			id="network-dhcp-mode"
			bind:value={dhcpMode}
			options={dhcpOptions}
			disabled={disabled}
		/>
	</FormField>

	<FormField
		label="L2 Segment"
		error={segmentError}
		helper="Operator-declared L2 segment for migratable cluster networks."
		labelFor="network-l2-segment"
	>
		<Input
			id="network-l2-segment"
			bind:value={l2Segment}
			placeholder="rack-a/leaf1"
			disabled={disabled || (identityDisabled && !l2SegmentEditable)}
			onblur={onSegmentBlur}
		/>
	</FormField>

	<FormField label="Network Role" labelFor="network-role">
		<Select
			id="network-role"
			bind:value={role}
			options={roleOptions}
			disabled={disabled || identityDisabled}
		/>
	</FormField>

	<FormField label="Migratable" helper="Requires an L2 segment and external or no DHCP." labelFor="network-migratable">
		<input
			id="network-migratable"
			type="checkbox"
			bind:checked={migratable}
			disabled={disabled}
			class="h-4 w-4 rounded-sm border-gray-300 text-primary focus:ring-primary"
		/>
	</FormField>

	<FormField
		label="Untagged"
		helper={tagged
			? 'Tagged VLANs carry 802.1Q on the uplink.'
			: 'This access network uses the uplink native VLAN.'}
		labelFor="network-untagged"
	>
		<input
			id="network-untagged"
			type="checkbox"
			bind:checked={untagged}
			disabled
			class="h-4 w-4 rounded-sm border-gray-300 text-primary focus:ring-primary"
		/>
	</FormField>
{/if}

<script lang="ts">
	import FormField from '#lib/components/shared/FormField.svelte';
	import Input from '#lib/components/primitives/TextInput.svelte';
	import Select from '#lib/components/primitives/Select.svelte';

	interface Props {
		name: string;
		bridgeName: string;
		cidr: string;
		gateway: string;
		ipamMode: string;
		dhcpEnabled: boolean;
		isDefault: boolean;
		editMode?: boolean;
		disabled?: boolean;
		showDhcpEnabled?: boolean;
		nameError?: string;
		bridgeNameError?: string;
		cidrError?: string;
		gatewayError?: string;
		onNameBlur?: () => void;
		onBridgeNameBlur?: () => void;
		onCidrBlur?: () => void;
		onGatewayBlur?: () => void;
	}

	let {
		name = $bindable(''),
		bridgeName = $bindable('chvbr0'),
		cidr = $bindable('10.0.0.0/24'),
		gateway = $bindable('10.0.0.1'),
		ipamMode = $bindable('internal'),
		dhcpEnabled = $bindable(true),
		isDefault = $bindable(false),
		editMode = false,
		disabled = false,
		showDhcpEnabled = true,
		nameError = '',
		bridgeNameError = '',
		cidrError = '',
		gatewayError = '',
		onNameBlur,
		onBridgeNameBlur,
		onCidrBlur,
		onGatewayBlur
	}: Props = $props();

	const ipamOptions = [
		{ value: 'internal', label: 'Internal' },
		{ value: 'external', label: 'External', disabled: true, title: 'Not available in this release' },
		{ value: 'none', label: 'None' }
	];
</script>

<FormField label="Name" error={nameError} required labelFor="network-name">
	<Input
		id="network-name"
		bind:value={name}
		placeholder="my-network"
		disabled={disabled}
		onblur={onNameBlur}
	/>
</FormField>

<FormField label="Bridge Name" error={bridgeNameError} required labelFor="bridge-name">
	<Input
		id="bridge-name"
		bind:value={bridgeName}
		placeholder="chvbr0"
		disabled={disabled || editMode}
		onblur={onBridgeNameBlur}
	/>
</FormField>

<FormField label="CIDR" error={cidrError} required labelFor="network-cidr">
	<Input
		id="network-cidr"
		bind:value={cidr}
		placeholder="10.0.0.0/24"
		disabled={disabled}
		onblur={onCidrBlur}
	/>
</FormField>

<FormField label="Gateway IP" error={gatewayError} required labelFor="gateway-ip">
	<Input
		id="gateway-ip"
		bind:value={gateway}
		placeholder="10.0.0.1"
		disabled={disabled}
		onblur={onGatewayBlur}
	/>
</FormField>

<FormField label="IPAM Mode" helper="External IPAM is not available in this release." labelFor="ipam-mode">
	<Select id="ipam-mode" bind:value={ipamMode} options={ipamOptions} disabled={disabled} />
</FormField>

{#if showDhcpEnabled}
	<FormField label="DHCP Enabled" labelFor="dhcp-enabled">
		<input
			id="dhcp-enabled"
			type="checkbox"
			bind:checked={dhcpEnabled}
			disabled={disabled}
			class="h-4 w-4 rounded-sm border-gray-300 text-primary focus:ring-primary"
		/>
	</FormField>
{/if}

<FormField label="Default Network" helper="Set as the default network for dev-install instances" labelFor="is-default">
	<input
		id="is-default"
		type="checkbox"
		bind:checked={isDefault}
		disabled={disabled}
		class="h-4 w-4 rounded-sm border-gray-300 text-primary focus:ring-primary"
	/>
</FormField>

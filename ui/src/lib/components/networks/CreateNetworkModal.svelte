<script lang="ts">
	import Modal from '#lib/components/primitives/Modal.svelte';
	import NetworkBasicsFields from './NetworkBasicsFields.svelte';
	import NetworkAccessFields from './NetworkAccessFields.svelte';
	import {
		EMPTY_ACCESS_FORM,
		accessFormFromNetwork,
		createL2Payload,
		isAccessFormValid,
		isBaseFormValid,
		updateL2Payload,
		validateBridgeName,
		validateCidr,
		validateDhcpCompatibility,
		validateGateway,
		validateMtu,
		validateNetworkName,
		validateSegment,
		validateUplink,
		validateVlan,
		type AccessForm
	} from './networkForm.ts';
	import { getStoredToken } from '#lib/api/client.ts';
	import { createNetwork, updateNetwork } from '#lib/bff/networks.ts';
	import { networkOperationContext } from '#lib/webui/network-operation-context.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import type {
		CreateNetworkInput,
		DhcpMode,
		NetworkDetailModel,
		NetworkRole,
		UpdateNetworkInput
	} from '#lib/bff/types.ts';

	interface Props {
		open?: boolean;
		onSuccess?: () => void;
		editMode?: boolean;
		network?: Omit<NetworkDetailModel, 'alerts'> & { alerts?: unknown };
	}

	let { open = $bindable(false), onSuccess, editMode = false, network }: Props = $props();

	let name = $state('');
	let bridgeName = $state('chvbr0');
	let cidr = $state('10.0.0.0/24');
	let gateway = $state('10.0.0.1');
	let dhcpEnabled = $state(true);
	let ipamMode = $state('internal');
	let isDefault = $state(false);
	let accessMode = $state<AccessForm['accessMode']>('bridge');
	let vlanId = $state('');
	let uplink = $state('');
	let mtu = $state('1500');
	let dhcpMode = $state<DhcpMode>('external');
	let l2Segment = $state('');
	let migratable = $state(false);
	let untagged = $state(false);
	let role = $state<NetworkRole>('tenant');
	let submitting = $state(false);
	let formError = $state('');
	let nameError = $state('');
	let bridgeNameError = $state('');
	let cidrError = $state('');
	let gatewayError = $state('');
	let vlanError = $state('');
	let uplinkError = $state('');
	let mtuError = $state('');
	let segmentError = $state('');

	// The L2 segment is immutable once stored, but a NULL stored segment may be
	// set exactly once, so edit mode keeps that field editable only while unset.
	const l2SegmentLocked = $derived(editMode && Boolean(network?.l2_segment_id));
	const networkRefreshOpts = { patterns: ['networks:'], throwOnRefreshFailure: true };

	function accessForm(): AccessForm {
		return { accessMode, vlanId, uplink, mtu, dhcpMode, l2Segment, migratable, untagged, role };
	}

	function resetForm() {
		name = '';
		bridgeName = 'chvbr0';
		cidr = '10.0.0.0/24';
		gateway = '10.0.0.1';
		dhcpEnabled = true;
		ipamMode = 'internal';
		isDefault = false;
		accessMode = EMPTY_ACCESS_FORM.accessMode;
		vlanId = EMPTY_ACCESS_FORM.vlanId;
		uplink = EMPTY_ACCESS_FORM.uplink;
		mtu = EMPTY_ACCESS_FORM.mtu;
		dhcpMode = EMPTY_ACCESS_FORM.dhcpMode;
		l2Segment = EMPTY_ACCESS_FORM.l2Segment;
		migratable = EMPTY_ACCESS_FORM.migratable;
		untagged = EMPTY_ACCESS_FORM.untagged;
		role = EMPTY_ACCESS_FORM.role;
		formError = '';
		nameError = '';
		bridgeNameError = '';
		cidrError = '';
		gatewayError = '';
		vlanError = '';
		uplinkError = '';
		mtuError = '';
		segmentError = '';
	}

	function validateAccess(): boolean {
		if (accessMode === 'bridge') {
			vlanError = '';
			uplinkError = '';
			mtuError = '';
			segmentError = '';
			return true;
		}
		vlanError = accessMode === 'tagged' ? validateVlan(vlanId) : '';
		uplinkError = validateUplink(uplink);
		mtuError = validateMtu(mtu);
		segmentError = validateSegment(migratable, l2Segment);
		const dhcpError = validateDhcpCompatibility(dhcpMode, migratable, l2Segment);
		return !vlanError && !uplinkError && !mtuError && !segmentError && !dhcpError;
	}

	function validate(): boolean {
		nameError = validateNetworkName(name);
		bridgeNameError = validateBridgeName(bridgeName);
		cidrError = validateCidr(cidr);
		gatewayError = validateGateway(gateway);
		return !nameError && !bridgeNameError && !cidrError && !gatewayError && validateAccess();
	}

	function isValid(): boolean {
		return (
			isBaseFormValid({ name, bridgeName, cidr, gateway }) && isAccessFormValid(accessForm())
		);
	}

	function formatError(err: unknown, fallback: string): string {
		if (!(err instanceof Error)) return fallback;
		const code = 'code' in err && typeof err.code === 'string' ? err.code : '';
		if (code && !err.message.includes(code)) return `${code}: ${err.message}`;
		return err.message || fallback;
	}

	async function handleSubmit(event?: Event) {
		event?.preventDefault();
		if (!validate()) return;

		submitting = true;
		formError = '';
		const access = accessForm();
		try {
			if (editMode && network) {
				const data: UpdateNetworkInput = {
					network_id: network.network_id,
					name: name.trim(),
					cidr: cidr.trim(),
					gateway: gateway.trim(),
					dhcp_enabled: accessMode === 'bridge' ? dhcpEnabled : dhcpMode === 'chv',
					ipam_mode: ipamMode as 'internal' | 'external' | 'none',
					is_default: isDefault,
					...updateL2Payload(access, !l2SegmentLocked)
				};
				await mutateWithRefresh(() => updateNetwork(data, getStoredToken() ?? undefined), {
					...networkRefreshOpts,
					errorMessage: 'Failed to update network',
					operation: networkOperationContext('update', { id: data.network_id, name: name.trim() })
				});
			} else {
				const data: CreateNetworkInput = {
					name: name.trim(),
					cidr: cidr.trim(),
					gateway: gateway.trim(),
					bridge_name: bridgeName.trim(),
					dhcp_enabled: accessMode === 'bridge' ? dhcpEnabled : dhcpMode === 'chv',
					ipam_mode: ipamMode as 'internal' | 'external' | 'none',
					is_default: isDefault,
					...createL2Payload(access)
				};
				await mutateWithRefresh(() => createNetwork(data, getStoredToken() ?? undefined), {
					...networkRefreshOpts,
					errorMessage: 'Failed to create network',
					operation: networkOperationContext('create', { name: name.trim() })
				});
			}
			open = false;
			onSuccess?.();
		} catch (err) {
			formError = formatError(err, editMode ? 'Failed to update network' : 'Failed to create network');
		} finally {
			submitting = false;
		}
	}

	// Populate form in edit mode or reset on close
	$effect(() => {
		if (open) {
			if (editMode && network) {
				name = network.name;
				bridgeName = network.bridge_name ?? network.bridge ?? 'chvbr0';
				cidr = network.cidr;
				gateway = network.gateway;
				dhcpEnabled = network.dhcp_enabled;
				ipamMode = network.ipam_mode;
				isDefault = network.is_default;
				const access = accessFormFromNetwork(network);
				accessMode = access.accessMode;
				vlanId = access.vlanId;
				uplink = access.uplink;
				mtu = access.mtu;
				dhcpMode = access.dhcpMode;
				l2Segment = access.l2Segment;
				migratable = access.migratable;
				untagged = access.untagged;
				role = access.role;
			}
		} else {
			resetForm();
		}
	});
</script>

<Modal bind:open title={editMode ? 'Edit network' : 'Create network'} width="wide" closeOnBackdrop={!submitting}>
	<form id="create-network-form" onsubmit={handleSubmit} class="space-y-5">
		{#if formError}
			<div class="rounded-sm border border-danger/30 bg-danger/10 px-3 py-2 text-sm text-danger" role="alert">
				{formError}
			</div>
		{/if}

		<NetworkBasicsFields
			bind:name
			bind:bridgeName
			bind:cidr
			bind:gateway
			bind:ipamMode
			bind:dhcpEnabled
			bind:isDefault
			{editMode}
			disabled={submitting}
			showDhcpEnabled={accessMode === 'bridge'}
			{nameError}
			{bridgeNameError}
			{cidrError}
			{gatewayError}
			onNameBlur={() => (nameError = validateNetworkName(name))}
			onBridgeNameBlur={() => (bridgeNameError = validateBridgeName(bridgeName))}
			onCidrBlur={() => (cidrError = validateCidr(cidr))}
			onGatewayBlur={() => (gatewayError = validateGateway(gateway))}
		/>

		<NetworkAccessFields
			bind:accessMode
			bind:vlanId
			bind:uplink
			bind:mtu
			bind:dhcpMode
			bind:l2Segment
			bind:migratable
			bind:untagged
			bind:role
			disabled={submitting}
			identityDisabled={editMode}
			l2SegmentEditable={!l2SegmentLocked}
			{vlanError}
			{uplinkError}
			{mtuError}
			{segmentError}
			onVlanBlur={() => (vlanError = validateVlan(vlanId))}
			onUplinkBlur={() => (uplinkError = accessMode === 'bridge' ? '' : validateUplink(uplink))}
			onMtuBlur={() => (mtuError = accessMode === 'bridge' ? '' : validateMtu(mtu))}
			onSegmentBlur={() =>
				(segmentError = accessMode === 'bridge' ? '' : validateSegment(migratable, l2Segment))}
		/>
	</form>

	{#snippet footer()}
		<button
			type="button"
			onclick={() => (open = false)}
			disabled={submitting}
			class="px-4 py-2 rounded-sm border border-line text-ink bg-(--content-surface) hover:bg-chrome transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
		>
			Cancel
		</button>
		<button
			type="submit"
			form="create-network-form"
			disabled={!isValid() || submitting}
			class="px-4 py-2 rounded-sm bg-(--action-primary-bg) text-(--action-primary-text) font-medium hover:bg-(--action-primary-bg-hover) transition-colors disabled:bg-(--content-disabled-bg) disabled:text-(--content-disabled-text) disabled:cursor-not-allowed flex items-center gap-2"
		>
			{#if submitting}
				<svg
					class="animate-spin h-4 w-4"
					xmlns="http://www.w3.org/2000/svg"
					fill="none"
					viewBox="0 0 24 24"
					aria-hidden="true"
				>
					<circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4"></circle>
					<path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z"></path>
				</svg>
			{/if}
			{submitting ? (editMode ? 'Saving...' : 'Creating...') : (editMode ? 'Save changes' : 'Create network')}
		</button>
	{/snippet}
</Modal>

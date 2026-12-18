<script lang="ts">
	import Modal from '#lib/components/primitives/Modal.svelte';
	import { createVm } from '#lib/bff/vms.ts';
	import { listImages } from '#lib/bff/images.ts';
	import { listNetworks } from '#lib/bff/networks.ts';
	import { listNodes } from '#lib/bff/nodes.ts';
	import { getStoredToken } from '#lib/api/client.ts';
	import { mutateWithRefresh, isMutationOutcomeError } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import { normalizeMutationResponse } from '#lib/webui/operation-outcome.ts';
	import { createVmOperationContext } from '#lib/webui/vm-operation-context.ts';
	import { buildCreateVmPayload } from '#lib/webui/create-vm-payload.ts';
	import VmStep1Form from './VmStep1Form.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import VmStep2Form from './VmStep2Form.svelte';
	import VmReviewPanel from './VmReviewPanel.svelte';
	import CreateVMModalFooter from './CreateVMModalFooter.svelte';

	interface Props {
		open?: boolean;
		onSuccess?: () => void;
	}

	let {
		open = $bindable(false),
		onSuccess
	}: Props = $props();

	let step = $state(1);

	// Data loaded from BFF
	let images = $state<{ image_id: string; name: string }[]>([]);
	let networks = $state<{ network_id: string; name: string; dhcp_enabled: boolean; ipam_mode: string; is_default: boolean }[]>([]);
	let nodes = $state<
		{
			node_id: string;
			name: string;
			schedulable: boolean;
			derived_health: string;
			cpu_free: number;
			memory_free: number;
		}[]
	>([]);
	let loadingData = $state(false);

	// Basic config
	let name = $state('');
	let imageId = $state('');
	let networkId = $state('');
	// cluster-1.0 E05: 'auto' sends policy=least-allocated (the explicit
	// opt-in to derived placement); a node id pins explicitly.
	let placementTarget = $state('auto');
	let vcpu = $state(2);
	let memoryMb = $state(2048);
	let volumeSizeGb = $state(10);

	// Cloud-init
	let userData = $state('#cloud-config\n');
	let username = $state('admin');
	let sshKey = $state('');

	// Advanced hypervisor overrides
	let advancedOpen = $state(false);
	let hvOverrides = $state<Record<string, boolean | string | undefined>>({});
	// G5 vsock monitoring transport opt-in (create-time only)
	let vsockEnabled = $state(false);

	let submitting = $state(false);
	let formError = $state('');
	let nameError = $state('');
	let outcomeOperationId = $state<string | null>(null);
	let outcomeKey = $state<string | null>(null);
	let outcomeTarget = $state('');
	const outcome = $derived(
		outcomeOperationId
			? operationOutcomes.byOperationId(outcomeOperationId)
			: operationOutcomes.byKey(outcomeKey)
	);

	const nameRegex = /^[a-z0-9-]+$/;

	function resetForm() {
		step = 1;
		name = '';
		imageId = '';
		networkId = '';
		placementTarget = 'auto';
		vcpu = 2;
		memoryMb = 2048;
		volumeSizeGb = 10;
		userData = '#cloud-config\n';
		username = 'admin';
		sshKey = '';
		advancedOpen = false;
		hvOverrides = {};
		vsockEnabled = false;
		formError = '';
		nameError = '';
		outcomeOperationId = null;
		outcomeKey = null;
		outcomeTarget = '';
	}

	async function loadData() {
		loadingData = true;
		try {
			const token = getStoredToken() ?? undefined;
			const [imgRes, netRes, nodeRes] = await Promise.all([
				listImages(token),
				listNetworks(token),
				listNodes({ page: 1, page_size: 200, filters: {} }, token)
			]);
			images = (imgRes.items as any[]).map((i) => ({
				image_id: i.image_id as string,
				name: i.name as string
			}));
			networks = (netRes.items as any[]).map((n) => ({
				network_id: n.network_id as string,
				name: n.name as string,
				dhcp_enabled: n.dhcp_enabled as boolean,
				ipam_mode: n.ipam_mode as string,
				is_default: n.is_default as boolean
			}));
			nodes = (nodeRes.items as any[]).map((n) => ({
				node_id: n.node_id as string,
				name: n.name as string,
				schedulable: Boolean(n.placement?.schedulable),
				derived_health: (n.placement?.derived_health as string) ?? (n.health as string),
				cpu_free: Number(n.placement?.cpu_free ?? 0),
				memory_free: Number(n.placement?.memory_free ?? 0)
			}));
			if (images.length > 0 && !imageId) {
				imageId = images[0].image_id;
			}
			if (networks.length > 0 && !networkId) {
				const defaultNet = networks.find((n) => n.is_default);
				networkId = defaultNet ? defaultNet.network_id : networks[0].network_id;
			}
		} catch (e) {
			// TODO: integrate structured logger instead of console
			// eslint-disable-next-line no-console
			console.error('Failed to load images/networks', e);
		} finally {
			loadingData = false;
		}
	}

	function validateName(): boolean {
		if (!name.trim()) {
			nameError = 'Name is required';
			return false;
		}
		if (!nameRegex.test(name)) {
			nameError = 'Name must contain only lowercase letters, numbers, and hyphens';
			return false;
		}
		if (name.startsWith('-') || name.endsWith('-')) {
			nameError = 'Name cannot start or end with a hyphen';
			return false;
		}
		nameError = '';
		return true;
	}

	function canProceedToStep2(): boolean {
		return (
			name.trim() !== '' &&
			nameRegex.test(name) &&
			!name.startsWith('-') &&
			!name.endsWith('-') &&
			imageId !== '' &&
			(imageId === 'default' || images.length > 0) &&
			networkId !== ''
		);
	}

	async function handleSubmit(event?: Event) {
		event?.preventDefault();
		submitting = true;
		formError = '';
		outcomeOperationId = null;
		outcomeKey = null;

		const token = getStoredToken() ?? undefined;
		const data = buildCreateVmPayload({
			name,
			imageId,
			networkId,
			placementTarget,
			vcpu,
			memoryMb,
			volumeSizeGb,
			userData,
			username,
			sshKey,
			hvOverrides,
			vsockEnabled
		});
		const operation = createVmOperationContext(name);
		outcomeTarget = name.trim();

		try {
			const result = await mutateWithRefresh(() => createVm(data, token), {
				patterns: ['vms:'],
				successMessage: 'Instance created',
				errorMessage: 'Could not create instance',
				operation
			});
			const normalized = normalizeMutationResponse(result, operation);
			if (normalized.disposition === 'operation' && normalized.operation) {
				outcomeOperationId = normalized.operation.operationId;
				return;
			}
			if (normalized.disposition === 'synchronous') {
				open = false;
				onSuccess?.();
			}
		} catch (err) {
			if (isMutationOutcomeError(err)) {
				if (err.outcomePhase === 'rejected') formError = err.message;
				else {
					outcomeKey = err.outcomeKey ?? null;
					outcomeOperationId = err.operationId ?? null;
				}
			} else {
				formError = err instanceof Error ? err.message : 'Could not create instance';
			}
		} finally {
			submitting = false;
		}
	}

	const selectedImage = $derived(images.find((i) => i.image_id === imageId) ?? { name: imageId || '—' });
	const selectedNetwork = $derived(networks.find((n) => n.network_id === networkId) ?? { name: networkId || '—' });
	const schedulableNodes = $derived(nodes.filter((n) => n.schedulable));
	const selectedNode = $derived(nodes.find((n) => n.node_id === placementTarget));
	const placementSummary = $derived(
		placementTarget === 'auto'
			? `Automatic (least allocated; ${schedulableNodes.length} schedulable hosts)`
			: `Pin to ${selectedNode?.name ?? placementTarget}`
	);

	const overrideCount = $derived(Object.values(hvOverrides).filter((v) => v !== undefined).length);
	const overrideSummary = $derived(() => {
		if (overrideCount === 0) return 'Inherit global settings';
		const entries = Object.entries(hvOverrides)
			.filter(([, v]) => v !== undefined)
			.map(([k, v]) => `${k}=${v}`);
		return `Custom (${overrideCount} override${overrideCount === 1 ? '' : 's'}): ${entries.join(', ')}`;
	});

	$effect(() => {
		if (!open) {
			resetForm();
		} else {
			loadData();
		}
	});
</script>

<Modal bind:open title="Create instance — Step {step} of 3" closeOnBackdrop={!submitting} width="wide" initialFocus={step === 1 ? '#vm-name' : step === 2 ? '#vm-username' : '[role="dialog"]'}>
	{#if formError}
		<div
			class="rounded-sm border border-danger/30 bg-danger/10 px-3 py-2 text-sm text-danger mb-4"
			role="alert"
		>
			{formError}
		</div>
	{/if}

	{#if outcome}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={outcomeTarget} />
	{:else if step === 1}
		<VmStep1Form
			bind:name
			bind:imageId
			bind:networkId
			bind:placementTarget
			bind:vcpu
			bind:memoryMb
			bind:volumeSizeGb
			bind:nameError
			{images}
			{networks}
			{nodes}
			{loadingData}
			bind:advancedOpen
			bind:hvOverrides
			bind:vsockEnabled
			{submitting}
			onNameBlur={validateName}
			onImageLinkClick={() => (open = false)}
		/>
	{:else if step === 2}
		<VmStep2Form
			bind:username
			bind:sshKey
			bind:userData
			{submitting}
		/>
	{:else}
		<VmReviewPanel
			{name}
			selectedImageName={selectedImage.name}
			selectedNetworkName={selectedNetwork.name}
			placementSummary={placementSummary}
			{volumeSizeGb}
			{vcpu}
			{memoryMb}
			{username}
			{vsockEnabled}
			overrideSummary={overrideSummary()}
		/>
	{/if}

	{#snippet footer()}
		<CreateVMModalFooter
			{step}
			{submitting}
			done={Boolean(outcome)}
			canProceedToStep2={canProceedToStep2}
			onCancel={() => (open = false)}
			onNext={() => (step += 1)}
			onBack={() => (step -= 1)}
			onSubmit={handleSubmit}
		/>
	{/snippet}
</Modal>

<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import VmNetworkAttachmentFields from './VmNetworkAttachmentFields.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { listNetworks } from '#lib/bff/networks.ts';
	import { attachVmNic, replaceVmNic } from '#lib/bff/vms.ts';
	import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import {
		attachNicOperation,
		buildAttachNicPayload,
		buildReplaceNicPayload,
		nextAttachmentId,
		normalizeNetworkOptions,
		replaceNicOperation,
		type NetworkOption
	} from '#lib/webui/vm-network.ts';
	import { untrack } from 'svelte';

	interface Props {
		open: boolean;
		mode: 'attach' | 'replace';
		vmId: string;
		vmName?: string;
		attachmentId?: string;
		initialNetworkId?: string;
		existingAttachmentIds?: string[];
	}

	let {
		open = $bindable(false),
		mode,
		vmId,
		vmName = '',
		attachmentId = '',
		initialNetworkId = '',
		existingAttachmentIds = []
	}: Props = $props();

	const ids = $props.id();
	let networks = $state<NetworkOption[]>([]);
	let selectedNetworkId = $state('');
	let macAddress = $state('');
	let pendingAttachmentId = $state('');
	let explicitAttachmentId = $state('');
	let loading = $state(false);
	let loadError = $state('');
	let formError = $state('');
	let submitting = $state(false);
	let outcomeKey = $state<string | null>(null);
	let outcomeOperationId = $state<string | null>(null);

	const vmLabel = $derived(vmName.trim() || vmId);
	const title = $derived(mode === 'replace' ? 'Change network' : 'Add NIC');
	const submitLabel = $derived(mode === 'replace' ? 'Save' : 'Add NIC');
	const outcome = $derived(
		outcomeOperationId
			? operationOutcomes.byOperationId(outcomeOperationId)
			: operationOutcomes.byKey(outcomeKey)
	);

	let loadRequest = 0;

	$effect(() => {
		if (!open) return;
		untrack(() => {
			selectedNetworkId = mode === 'replace' ? initialNetworkId : '';
			macAddress = '';
			pendingAttachmentId = '';
			explicitAttachmentId = '';
			loadError = '';
			formError = '';
			submitting = false;
			outcomeKey = null;
			outcomeOperationId = null;
			networks = [];
			loading = true;
			const request = ++loadRequest;
			const token = getStoredToken() ?? undefined;
			void listNetworks(token)
				.then((response) => {
					if (request !== loadRequest) return;
					networks = normalizeNetworkOptions(response.items ?? []);
					if (selectedNetworkId && !networks.some((item) => item.network_id === selectedNetworkId)) {
						selectedNetworkId = '';
					}
				})
				.catch((err: unknown) => {
					if (request !== loadRequest) return;
					loadError = err instanceof Error && err.message ? err.message : 'Could not load networks';
				})
				.finally(() => {
					if (request === loadRequest) loading = false;
				});
		});
	});

	function selectedNetworkName(): string {
		return (
			networks.find((item) => item.network_id === selectedNetworkId.trim())?.name || selectedNetworkId
		);
	}

	async function handleSubmit() {
		if (submitting) return;
		formError = '';
		outcomeKey = null;
		outcomeOperationId = null;
		const token = getStoredToken() ?? undefined;
		const input = { vmId, networkId: selectedNetworkId, macAddress };
		let call: () => Promise<unknown>;
		let operation;
		if (mode === 'replace') {
			const validation = buildReplaceNicPayload({ ...input, attachmentId });
			if (!validation.ok) {
				formError = validation.error;
				return;
			}
			call = () => replaceVmNic(validation.payload, token);
			operation = replaceNicOperation(vmId, vmName, attachmentId, selectedNetworkName());
		} else {
			if (!selectedNetworkId.trim()) {
				formError = 'Select a network.';
				return;
			}
			let attachmentId = explicitAttachmentId.trim();
			if (!attachmentId) {
				try {
					pendingAttachmentId ||= nextAttachmentId(vmId, selectedNetworkId, existingAttachmentIds);
				} catch (err) {
					formError =
						err instanceof Error && err.message
							? err.message
							: 'Could not derive a NIC id; enter one explicitly.';
					return;
				}
				attachmentId = pendingAttachmentId;
			}
			const validation = buildAttachNicPayload({ ...input, attachmentId });
			if (!validation.ok) {
				formError = validation.error;
				return;
			}
			call = () => attachVmNic(validation.payload, token);
			operation = attachNicOperation(vmId, vmName, selectedNetworkName());
		}
		submitting = true;
		try {
			await mutateWithRefresh(call, {
				patterns: ['vms:'],
				detailId: vmId,
				successMessage: mode === 'replace' ? 'Change network accepted' : 'Add NIC accepted',
				throwOnRefreshFailure: true,
				operation
			});
			open = false;
		} catch (err) {
			if (isMutationOutcomeError(err)) {
				if (err.outcomePhase === 'rejected') {
					formError = err.message;
				} else {
					outcomeKey = err.outcomeKey ?? null;
					outcomeOperationId = err.operationId ?? null;
					if (!outcomeKey && !outcomeOperationId) formError = err.message;
				}
			} else {
				formError =
					err instanceof Error && err.message ? err.message : 'Network attachment change failed';
			}
		} finally {
			submitting = false;
		}
	}
</script>

<Modal bind:open {title} description={`${title} for ${vmLabel}. The instance must be stopped.`} closeDisabled={submitting}>
	{#if outcome}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={vmLabel} />
	{:else}
		<form
			class="network-form"
			onsubmit={(event) => {
				event.preventDefault();
				void handleSubmit();
			}}
		>
			<VmNetworkAttachmentFields
				{ids}
				{mode}
				{networks}
				{loading}
				{submitting}
				bind:selectedNetworkId
				bind:macAddress
				bind:explicitAttachmentId
				{loadError}
				{formError}
				onNetworkChange={() => (pendingAttachmentId = '')}
			/>
		</form>
	{/if}
	{#snippet footer()}
		{#if outcome}
			<Button type="button" variant="secondary" size="sm" onclick={() => (open = false)}>
				Close
			</Button>
		{:else}
			<Button
				type="button"
				variant="secondary"
				size="sm"
				disabled={submitting}
				onclick={() => (open = false)}
			>
				Cancel
			</Button>
			<Button
				type="button"
				variant="primary"
				size="sm"
				loading={submitting}
				disabled={loading || submitting || !selectedNetworkId}
				onclick={handleSubmit}
			>
				{submitLabel}
			</Button>
		{/if}
	{/snippet}
</Modal>

<style>
	.network-form {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}
</style>

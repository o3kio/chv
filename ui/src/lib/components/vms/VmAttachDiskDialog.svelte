<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import FormField from '#lib/components/shared/FormField.svelte';
	import Select from '#lib/components/primitives/Select.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { listVolumes, mutateVolume } from '#lib/bff/volumes.ts';
	import type { VolumeListItem } from '#lib/bff/types.ts';
	import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import {
		attachDiskOperation,
		buildAttachVolumePayload,
		collectAllVolumePages,
		filterUnattachedVolumesForNode,
		VOLUME_LIST_PAGE_SIZE
	} from '#lib/webui/vm-disks.ts';

	interface Props {
		open: boolean;
		vmId: string;
		vmName?: string;
		nodeId: string;
	}

	let { open = $bindable(false), vmId, vmName = '', nodeId }: Props = $props();

	const ids = $props.id();
	let volumes = $state<VolumeListItem[]>([]);
	let selectedId = $state('');
	let loading = $state(false);
	let submitting = $state(false);
	let loadError = $state('');
	let formError = $state('');
	let outcomeKey = $state<string | null>(null);
	let outcomeOperationId = $state<string | null>(null);
	let outcomeLocked = $state(false);
	let outcomeMessage = $state('');

	const nodeUnavailable = $derived(nodeId.trim() === '');
	const vmLabel = $derived(vmName.trim() || vmId);
	const outcome = $derived(
		outcomeOperationId
			? operationOutcomes.byOperationId(outcomeOperationId)
			: operationOutcomes.byKey(outcomeKey)
	);
	const options = $derived(
		volumes.map((volume) => ({
			value: volume.volume_id,
			label: `${volume.name || volume.volume_id} (${volume.volume_id}) — ${volume.size || 'size not observed'}`
		}))
	);

	$effect(() => {
		if (open) {
			void loadVolumes();
		} else {
			selectedId = '';
			formError = '';
			loadError = '';
			clearOutcome();
		}
	});

	function errorText(err: unknown, fallback: string): string {
		return err instanceof Error && err.message ? err.message : fallback;
	}

	function clearOutcome() {
		outcomeKey = null;
		outcomeOperationId = null;
		outcomeLocked = false;
		outcomeMessage = '';
	}

	async function loadVolumes() {
		selectedId = '';
		formError = '';
		loadError = '';
		clearOutcome();
		if (nodeUnavailable) {
			volumes = [];
			return;
		}
		loading = true;
		try {
			const token = getStoredToken() ?? undefined;
			const items = await collectAllVolumePages((page) =>
				listVolumes({ page, page_size: VOLUME_LIST_PAGE_SIZE, filters: {} }, token)
			);
			volumes = filterUnattachedVolumesForNode(items, nodeId);
		} catch (err) {
			volumes = [];
			loadError = errorText(err, 'Failed to load volumes');
		} finally {
			loading = false;
		}
	}

	async function handleAttach() {
		if (submitting || outcomeLocked) return;
		formError = '';
		const selected = volumes.find((volume) => volume.volume_id === selectedId);
		if (!selected) {
			formError = 'Select an unattached volume on the instance host.';
			return;
		}
		submitting = true;
		clearOutcome();
		const token = getStoredToken() ?? undefined;
		const label = selected.name || selected.volume_id;
		try {
			await mutateWithRefresh(
				() => mutateVolume(buildAttachVolumePayload(selected.volume_id, vmId), token),
				{
					patterns: ['volumes:', 'vms:'],
					detailId: vmId,
					successMessage: `Attach volume ${label} accepted`,
					throwOnRefreshFailure: true,
					operation: attachDiskOperation(selected.volume_id, label, 'Attach existing disk')
				}
			);
			open = false;
		} catch (err) {
			if (isMutationOutcomeError(err) && err.outcomePhase !== 'rejected') {
				outcomeKey = err.outcomeKey ?? null;
				outcomeOperationId = err.operationId ?? null;
				outcomeLocked = true;
				outcomeMessage = err.message;
			} else {
				formError = errorText(err, 'Attach failed');
			}
		} finally {
			submitting = false;
		}
	}
</script>

<Modal
	bind:open
	title="Attach existing disk"
	description={`Choose an unattached volume on host ${nodeId || 'unknown'} to attach to ${vmLabel}.`}
	closeDisabled={submitting}
>
	<div class="attach-body">
		{#if outcome}
			<OperationOutcomeNotice entry={outcome} fallbackTarget={vmLabel} />
		{:else if outcomeLocked}
			<div class="form-error" role="alert" data-testid="attach-disk-outcome">
				{outcomeMessage || 'The attach outcome is unknown — reconcile before retrying.'}
			</div>
		{:else if nodeUnavailable}
			<div class="form-error" role="alert" data-testid="attach-disk-error">
				Instance host placement is unavailable; volumes cannot be matched to this instance.
			</div>
		{:else if loading}
			<p class="hint">Loading unattached volumes...</p>
		{:else if loadError}
			<div class="form-error" role="alert" data-testid="attach-disk-error">{loadError}</div>
		{:else if options.length === 0}
			<p class="hint">No unattached volumes are available on host {nodeId}.</p>
		{:else}
			<FormField label="Volume" required labelFor={`${ids}-volume`}>
				<Select
					id={`${ids}-volume`}
					bind:value={selectedId}
					{options}
					placeholder="Select an unattached volume..."
					disabled={submitting}
				/>
			</FormField>
		{/if}
		{#if formError}
			<div class="form-error" role="alert" data-testid="attach-disk-error">{formError}</div>
		{/if}
	</div>
	{#snippet footer()}
		{#if outcome || outcomeLocked}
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
				disabled={!selectedId || loading || submitting}
				onclick={handleAttach}
			>
				Attach
			</Button>
		{/if}
	{/snippet}
</Modal>

<style>
	.attach-body {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.hint {
		margin: 0;
		font-size: var(--chv-text-sm);
		color: var(--shell-text-muted);
	}

	.form-error {
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--color-danger);
		border-radius: 0.3rem;
		background: var(--color-danger-light);
		color: var(--color-danger);
		font-size: var(--chv-text-sm);
		margin: 0;
	}
</style>

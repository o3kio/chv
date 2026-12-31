<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import FormField from '#lib/components/shared/FormField.svelte';
	import Input from '#lib/components/primitives/TextInput.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { mutateVolume } from '#lib/bff/volumes.ts';
	import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import {
		ONLINE_RESIZE_ACCEPTED_PENDING_NOTE,
		ONLINE_RESIZE_DEVICE_GROWTH_NOTE,
		buildOnlineResizeVolumePayload,
		buildResizeVolumePayload,
		GUEST_FILESYSTEM_GROWTH_NOTE,
		RESIZE_ACCEPTED_PENDING_NOTE
	} from '#lib/webui/vm-disks.ts';
	import { untrack } from 'svelte';

	interface Props {
		open: boolean;
		vmId: string;
		vmName?: string;
		volumeId: string;
		volumeName: string;
		currentBytes: number;
		currentSizeLabel: string;
		expectedGeneration: number;
		/** #1203: online mode requires capability-gated durable attachment identity. */
		online?: boolean;
		attachmentId?: string;
	}

	let {
		open = $bindable(false),
		vmId,
		vmName = '',
		volumeId,
		volumeName,
		currentBytes,
		currentSizeLabel,
		expectedGeneration,
		online = false,
		attachmentId = ''
	}: Props = $props();

	const GIB = 1024 ** 3;
	const ids = $props.id();
	let resizeSizeGb = $state(1);
	let resizeError = $state('');
	let submitting = $state(false);
	let formError = $state('');
	let outcomeKey = $state<string | null>(null);
	let outcomeOperationId = $state<string | null>(null);
	let outcomeLocked = $state(false);
	let outcomeMessage = $state('');

	const vmLabel = $derived(vmName.trim() || vmId);
	const label = $derived(volumeName.trim() || volumeId);
	const outcome = $derived(
		outcomeOperationId
			? operationOutcomes.byOperationId(outcomeOperationId)
			: operationOutcomes.byKey(outcomeKey)
	);

	$effect(() => {
		if (open) {
			untrack(() => {
				resizeSizeGb = Math.max(1, Math.ceil(currentBytes / GIB));
				resizeError = '';
				submitting = false;
				formError = '';
				clearOutcome();
			});
		}
	});

	function clearOutcome() {
		outcomeKey = null;
		outcomeOperationId = null;
		outcomeLocked = false;
		outcomeMessage = '';
	}

	function validate(): number | null {
		resizeError = '';
		if (!Number.isFinite(resizeSizeGb) || !Number.isInteger(resizeSizeGb) || resizeSizeGb < 1) {
			resizeError = 'Size must be a whole number of at least 1 GiB';
			return null;
		}
		const newBytes = resizeSizeGb * GIB;
		if (!Number.isSafeInteger(newBytes)) {
			resizeError = 'New size is too large';
			return null;
		}
		if (newBytes <= currentBytes) {
			resizeError = 'New size must be larger than current size';
			return null;
		}
		return newBytes;
	}

	async function handleResize() {
		if (submitting || outcomeLocked) return;
		const newBytes = validate();
		if (newBytes === null) return;
		if (online && !attachmentId.trim()) {
			formError =
				'Online resize requires a resolved durable attachment_id from the server gate.';
			return;
		}
		submitting = true;
		formError = '';
		clearOutcome();
		const token = getStoredToken() ?? undefined;
		try {
			await mutateWithRefresh(
				() =>
					mutateVolume(
						online
							? buildOnlineResizeVolumePayload(
									volumeId,
									newBytes,
									expectedGeneration,
									attachmentId
								)
							: buildResizeVolumePayload(volumeId, newBytes, expectedGeneration),
						token
					),
				{
					patterns: ['volumes:', 'vms:'],
					detailId: vmId,
					successMessage: online
						? `Online resize for volume ${label} accepted`
						: `Resize volume ${label} accepted`,
					throwOnRefreshFailure: true,
					// No fixed errorMessage: retain the backend refusal verbatim.
					operation: {
						action: 'ResizeVolume',
						actionLabel: online ? 'Resize disk online' : 'Resize disk',
						targetKind: 'volume',
						targetId: volumeId,
						targetLabel: label,
						pendingNote: online
							? ONLINE_RESIZE_ACCEPTED_PENDING_NOTE
							: RESIZE_ACCEPTED_PENDING_NOTE,
						expectOperationReference: true
					}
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
				formError = err instanceof Error && err.message ? err.message : 'Resize failed';
			}
		} finally {
			submitting = false;
		}
	}
</script>

<Modal
	bind:open
	title={online ? 'Resize disk online' : 'Resize disk'}
	description={online
		? `Grow "${label}" while attached to running instance ${vmLabel}.`
		: `Grow "${label}" attached to ${vmLabel}.`}
	closeDisabled={submitting}
>
	{#if outcome}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={`${vmLabel} / ${label}`} />
	{:else if outcomeLocked}
		<div class="form-error" role="alert" data-testid="disk-resize-outcome">
			{outcomeMessage || 'The resize outcome is unknown — reconcile before retrying.'}
		</div>
	{:else}
		<div class="resize-body">
			<p class="detail">
				Current size: <strong>{currentSizeLabel || 'Not available'}</strong>. Growth only; shrinking is
				not supported.
			</p>
			<FormField label="New size (GiB)" required labelFor={`${ids}-size`} error={resizeError}>
				<Input
					id={`${ids}-size`}
					type="number"
					bind:value={resizeSizeGb}
					min={1}
					step={1}
					disabled={submitting}
				/>
			</FormField>
			{#if online}
				<p class="note" role="note" data-testid="disk-online-resize-note">
					{ONLINE_RESIZE_DEVICE_GROWTH_NOTE}
				</p>
			{:else}
				<p class="note" role="note" data-testid="disk-resize-guest-note">
					{GUEST_FILESYSTEM_GROWTH_NOTE}
				</p>
			{/if}
			{#if formError}
				<div class="form-error" role="alert" data-testid="disk-resize-error">{formError}</div>
			{/if}
		</div>
	{/if}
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
				disabled={submitting}
				onclick={handleResize}
			>
				Resize
			</Button>
		{/if}
	{/snippet}
</Modal>

<style>
	.resize-body {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.detail {
		margin: 0;
		font-size: var(--chv-text-sm);
		color: var(--shell-text);
	}

	.note {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--status-warning-border);
		border-radius: 0.3rem;
		background: var(--status-warning-bg);
		color: var(--status-warning-text);
		font-size: var(--chv-text-sm);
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

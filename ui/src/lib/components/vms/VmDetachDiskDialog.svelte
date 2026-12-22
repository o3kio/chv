<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { mutateVolume } from '#lib/bff/volumes.ts';
	import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import {
		buildDetachVolumePayload,
		DETACH_ACCEPTED_PENDING_NOTE
	} from '#lib/webui/vm-disks.ts';
	import { untrack } from 'svelte';

	interface Props {
		open: boolean;
		vmId: string;
		vmName?: string;
		volumeId: string;
		volumeName: string;
	}

	let {
		open = $bindable(false),
		vmId,
		vmName = '',
		volumeId,
		volumeName
	}: Props = $props();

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

	async function handleDetach() {
		if (submitting || outcomeLocked) return;
		formError = '';
		submitting = true;
		clearOutcome();
		const token = getStoredToken() ?? undefined;
		try {
			await mutateWithRefresh(
				() => mutateVolume(buildDetachVolumePayload(volumeId, vmId), token),
				{
					patterns: ['volumes:', 'vms:'],
					detailId: vmId,
					successMessage: `Detach volume ${label} accepted`,
					throwOnRefreshFailure: true,
					// No fixed errorMessage: retain the backend's refusal text verbatim.
					operation: {
						action: 'DetachVolume',
						actionLabel: 'Detach disk',
						targetKind: 'volume',
						targetId: volumeId,
						targetLabel: label,
						pendingNote: DETACH_ACCEPTED_PENDING_NOTE,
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
				formError = err instanceof Error && err.message ? err.message : 'Detach failed';
			}
		} finally {
			submitting = false;
		}
	}
</script>

<Modal
	bind:open
	title="Detach disk"
	description={`Detach "${label}" from ${vmLabel}.`}
	closeDisabled={submitting}
>
	{#if outcome}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={`${vmLabel} / ${label}`} />
	{:else if outcomeLocked}
		<div class="form-error" role="alert" data-testid="detach-disk-outcome">
			{outcomeMessage || 'The detach outcome is unknown — reconcile before retrying.'}
		</div>
	{:else}
		<div class="detach-body">
			<p class="warning" role="alert" data-testid="detach-disk-warning">
				The guest must not be using this volume before you detach it. Detaching a volume that is
				still in use can cause data loss or guest I/O errors.
			</p>
			<p class="detail">
				Volume: <strong>{label}</strong> (<code>{volumeId}</code>)
			</p>
			{#if formError}
				<div class="form-error" role="alert" data-testid="detach-disk-error">{formError}</div>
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
				variant="danger"
				size="sm"
				loading={submitting}
				disabled={submitting}
				onclick={handleDetach}
			>
				Detach
			</Button>
		{/if}
	{/snippet}
</Modal>

<style>
	.detach-body {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.warning {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--status-warning-border);
		border-radius: 0.3rem;
		background: var(--status-warning-bg);
		color: var(--status-warning-text);
		font-size: var(--chv-text-sm);
	}

	.detail {
		margin: 0;
		font-size: var(--chv-text-sm);
		color: var(--shell-text);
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

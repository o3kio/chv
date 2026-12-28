<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { detachVmIsoMedia } from '#lib/bff/vms.ts';
	import type { MediaAttachment } from '#lib/bff/types.ts';
	import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import {
		buildIsoMediaDetachPayload,
		detachIsoMediaOperation,
		ISO_MEDIA_DETACH_NOTE
	} from '#lib/webui/vm-media.ts';
	import { untrack } from 'svelte';

	interface Props {
		open: boolean;
		vmId: string;
		vmName?: string;
		attachment: MediaAttachment | null;
		expectedGeneration?: number;
	}

	let {
		open = $bindable(false),
		vmId,
		vmName = '',
		attachment,
		expectedGeneration
	}: Props = $props();

	let submitting = $state(false);
	let formError = $state('');
	let outcomeKey = $state<string | null>(null);
	let outcomeOperationId = $state<string | null>(null);

	const vmLabel = $derived(vmName.trim() || vmId);
	const attachmentId = $derived(attachment?.attachment_id ?? '');
	const outcome = $derived(
		outcomeOperationId
			? operationOutcomes.byOperationId(outcomeOperationId)
			: operationOutcomes.byKey(outcomeKey)
	);

	$effect(() => {
		if (!open) return;
		untrack(() => {
			submitting = false;
			formError = '';
			outcomeKey = null;
			outcomeOperationId = null;
		});
	});

	async function handleDetach() {
		if (submitting || !attachment) return;
		formError = '';
		outcomeKey = null;
		outcomeOperationId = null;
		const validation = buildIsoMediaDetachPayload({
			vmId,
			attachmentId: attachment.attachment_id,
			expectedGeneration
		});
		if (!validation.ok) {
			formError = validation.error;
			return;
		}
		submitting = true;
		const token = getStoredToken() ?? undefined;
		try {
			await mutateWithRefresh(() => detachVmIsoMedia(validation.payload, token), {
				patterns: ['vms:'],
				detailId: vmId,
				successMessage: 'Detach ISO media accepted',
				throwOnRefreshFailure: true,
				operation: detachIsoMediaOperation(vmId, vmName, attachment.attachment_id)
			});
			open = false;
		} catch (err) {
			if (isMutationOutcomeError(err) && err.outcomePhase !== 'rejected') {
				outcomeKey = err.outcomeKey ?? null;
				outcomeOperationId = err.operationId ?? null;
			} else {
				formError =
					err instanceof Error && err.message ? err.message : 'ISO media detach failed';
			}
		} finally {
			submitting = false;
		}
	}
</script>

<Modal
	bind:open
	title="Detach ISO media (read-only disk)"
	description={`Detach "${attachmentId}" from ${vmLabel}?`}
	closeDisabled={submitting}
>
	{#if outcome}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={`${vmLabel} / ${attachmentId}`} />
	{:else}
		<div class="detach-body">
			<p class="detail">
				ISO media attachment: <strong>{attachmentId}</strong>
			</p>
			{#if attachment?.source_path}
				<p class="detail">Host file: <code>{attachment.source_path}</code></p>
			{/if}
			<p class="hint" data-testid="iso-media-detach-note">{ISO_MEDIA_DETACH_NOTE}</p>
			{#if formError}
				<div class="form-error" role="alert" data-testid="iso-media-detach-error">
					{formError}
				</div>
			{/if}
		</div>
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
				variant="danger"
				size="sm"
				loading={submitting}
				disabled={submitting || !attachment}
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
		margin: 0;
	}
	.detail {
		margin: 0;
		font-size: var(--chv-text-sm);
		color: var(--shell-text);
	}
	.hint {
		margin: 0;
		font-size: var(--chv-text-sm);
		color: var(--shell-text-muted);
	}
	.form-error {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--color-danger);
		border-radius: 0.3rem;
		background: var(--color-danger-light);
		color: var(--color-danger);
		font-size: var(--chv-text-sm);
	}
</style>

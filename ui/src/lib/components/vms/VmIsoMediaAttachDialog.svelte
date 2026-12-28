<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { attachVmIsoMedia } from '#lib/bff/vms.ts';
	import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import {
		attachIsoMediaOperation,
		buildIsoMediaAttachPayload,
		mediaSourceName
	} from '#lib/webui/vm-media.ts';
	import { untrack } from 'svelte';

	interface Props {
		open: boolean;
		vmId: string;
		vmName?: string;
		expectedGeneration?: number;
		existingAttachmentIds?: string[];
	}

	let {
		open = $bindable(false),
		vmId,
		vmName = '',
		expectedGeneration,
		existingAttachmentIds = []
	}: Props = $props();

	const ids = $props.id();
	let sourcePath = $state('');
	let attachmentId = $state('');
	let submitting = $state(false);
	let formError = $state('');
	let outcomeKey = $state<string | null>(null);
	let outcomeOperationId = $state<string | null>(null);

	const vmLabel = $derived(vmName.trim() || vmId);
	const outcome = $derived(
		outcomeOperationId
			? operationOutcomes.byOperationId(outcomeOperationId)
			: operationOutcomes.byKey(outcomeKey)
	);

	$effect(() => {
		if (!open) return;
		untrack(() => {
			sourcePath = '';
			attachmentId = '';
			submitting = false;
			formError = '';
			outcomeKey = null;
			outcomeOperationId = null;
		});
	});

	async function handleSubmit() {
		if (submitting) return;
		formError = '';
		outcomeKey = null;
		outcomeOperationId = null;
		const validation = buildIsoMediaAttachPayload({
			vmId,
			sourcePath,
			attachmentId,
			expectedGeneration,
			existingAttachmentIds
		});
		if (!validation.ok) {
			formError = validation.error;
			return;
		}
		submitting = true;
		const token = getStoredToken() ?? undefined;
		try {
			await mutateWithRefresh(() => attachVmIsoMedia(validation.payload, token), {
				patterns: ['vms:'],
				detailId: vmId,
				successMessage: 'Attach ISO media accepted',
				throwOnRefreshFailure: true,
				operation: attachIsoMediaOperation(
					vmId,
					vmName,
					validation.payload.attachment_id || mediaSourceName(validation.payload.source_path)
				)
			});
			open = false;
		} catch (err) {
			if (isMutationOutcomeError(err) && err.outcomePhase !== 'rejected') {
				outcomeKey = err.outcomeKey ?? null;
				outcomeOperationId = err.operationId ?? null;
			} else {
				formError =
					err instanceof Error && err.message ? err.message : 'ISO media attach failed';
			}
		} finally {
			submitting = false;
		}
	}
</script>

<Modal
	bind:open
	title="Attach ISO media (read-only disk)"
	description={`Attach read-only ISO media to ${vmLabel} for the next boot. The instance must be stopped.`}
	closeDisabled={submitting}
>
	{#if outcome}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={vmLabel} />
	{:else}
		<form
			class="media-form"
			onsubmit={(event) => {
				event.preventDefault();
				void handleSubmit();
			}}
		>
			<div class="field">
				<label class="form-label" for={`${ids}-source`}>Source path (node-local)</label>
				<input
					id={`${ids}-source`}
					class="form-input"
					type="text"
					bind:value={sourcePath}
					placeholder="/srv/chv-media/install.iso"
					disabled={submitting}
					data-testid="iso-media-source-input"
				/>
				<p class="hint">
					Use an absolute path under the node media root that an administrator has
					registered/approved. Relative paths, URLs, traversal, and symlink escapes are rejected.
				</p>
			</div>
			<div class="field">
				<label class="form-label" for={`${ids}-attachment`}>Attachment id (optional)</label>
				<input
					id={`${ids}-attachment`}
					class="form-input"
					type="text"
					bind:value={attachmentId}
					placeholder="Leave blank to let the server generate one"
					disabled={submitting}
					data-testid="iso-media-attachment-id-input"
				/>
				<p class="hint">
					Optional safe ASCII id; unique across storage, network, and ISO media attachments.
					Maximum 128 characters.
				</p>
			</div>
			<p class="hint" data-testid="iso-media-read-only-note">
				The media is always attached as a read-only raw disk; mutable media is not supported.
				Acceptance updates next-boot configuration only and does not claim live device presence
				or boot success.
			</p>
			{#if formError}
				<div class="form-error" role="alert" data-testid="iso-media-attach-error">{formError}</div>
			{/if}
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
				disabled={submitting || !sourcePath.trim()}
				onclick={handleSubmit}
			>
				Attach ISO media
			</Button>
		{/if}
	{/snippet}
</Modal>

<style>
	.media-form {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}
	.field {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}
	.form-label {
		font-size: var(--chv-text-sm);
		font-weight: 500;
		color: var(--shell-text);
	}
	.form-input {
		width: 100%;
		padding: 0.5rem 0.75rem;
		font-size: var(--chv-text-sm);
		color: var(--shell-text);
		background: var(--content-surface);
		border: 1px solid var(--content-control-border);
		border-radius: 0.35rem;
		outline: none;
	}
	.form-input:focus {
		border-color: var(--content-focus);
		box-shadow: 0 0 0 2px color-mix(in srgb, var(--content-focus) 20%, transparent);
	}
	.hint {
		margin: 0;
		font-size: var(--chv-text-xs);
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

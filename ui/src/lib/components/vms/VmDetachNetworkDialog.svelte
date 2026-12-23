<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { detachVmNic } from '#lib/bff/vms.ts';
	import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import {
		buildDetachNicPayload,
		detachNicOperation,
		nicDisplayName
	} from '#lib/webui/vm-network.ts';
	import type { AttachedNic } from '#lib/bff/types.ts';
	import { untrack } from 'svelte';

	interface Props {
		open: boolean;
		vmId: string;
		vmName?: string;
		nic: AttachedNic | null;
	}

	let { open = $bindable(false), vmId, vmName = '', nic }: Props = $props();

	let submitting = $state(false);
	let formError = $state('');
	let outcomeKey = $state<string | null>(null);
	let outcomeOperationId = $state<string | null>(null);

	const vmLabel = $derived(vmName.trim() || vmId);
	const networkLabel = $derived(nic ? nicDisplayName(nic) : '');
	const attachmentId = $derived(nic?.nic_id ?? '');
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
		if (submitting || !nic) return;
		formError = '';
		outcomeKey = null;
		outcomeOperationId = null;
		submitting = true;
		const token = getStoredToken() ?? undefined;
		try {
			await mutateWithRefresh(
				() => detachVmNic(buildDetachNicPayload(vmId, attachmentId), token),
				{
					patterns: ['vms:'],
					detailId: vmId,
					successMessage: `Remove NIC ${networkLabel} accepted`,
					throwOnRefreshFailure: true,
					operation: detachNicOperation(vmId, vmName, attachmentId, networkLabel)
				}
			);
			open = false;
		} catch (err) {
			if (isMutationOutcomeError(err) && err.outcomePhase !== 'rejected') {
				outcomeKey = err.outcomeKey ?? null;
				outcomeOperationId = err.operationId ?? null;
			} else {
				formError = err instanceof Error && err.message ? err.message : 'Remove NIC failed';
			}
		} finally {
			submitting = false;
		}
	}
</script>

<Modal
	bind:open
	title="Remove NIC"
	description={`Remove "${networkLabel}" from ${vmLabel}?`}
	closeDisabled={submitting}
>
	{#if outcome}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={`${vmLabel} / ${networkLabel}`} />
	{:else}
		<div class="detach-body">
			<p class="detail">
				NIC: <strong>{networkLabel}</strong> (<code>{attachmentId}</code>)
			</p>
			<p class="hint">
				The instance must be stopped. The NIC is removed from the persisted configuration and its
				nwd port is deleted when the task completes.
			</p>
			{#if formError}
				<div class="form-error" role="alert" data-testid="detach-network-error">{formError}</div>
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
				disabled={submitting || !nic}
				onclick={handleDetach}
			>
				Remove NIC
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

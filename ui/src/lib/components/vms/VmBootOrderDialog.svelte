<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { updateVmBootOrder } from '#lib/bff/vms.ts';
	import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import {
		BOOT_ORDER_NEXT_BOOT_LABEL,
		BOOT_ORDER_NEXT_BOOT_NOTE,
		bootOrderOperation,
		buildBootOrderPayload,
		validateBootOrderSelection
	} from '#lib/webui/vm-media.ts';
	import { untrack } from 'svelte';

	interface Props {
		open: boolean;
		vmId: string;
		vmName?: string;
		candidates?: string[];
		currentOrder?: string[];
		expectedGeneration?: number;
	}

	let {
		open = $bindable(false),
		vmId,
		vmName = '',
		candidates = [],
		currentOrder = [],
		expectedGeneration
	}: Props = $props();

	let selected = $state<string[]>([]);
	let submitting = $state(false);
	let formError = $state('');
	let outcomeKey = $state<string | null>(null);
	let outcomeOperationId = $state<string | null>(null);

	const vmLabel = $derived(vmName.trim() || vmId);
	const optionIds = $derived([...new Set([...candidates, ...currentOrder])]);
	const candidateSet = $derived(new Set(candidates));
	const outcome = $derived(
		outcomeOperationId
			? operationOutcomes.byOperationId(outcomeOperationId)
			: operationOutcomes.byKey(outcomeKey)
	);

	$effect(() => {
		if (!open) return;
		untrack(() => {
			selected = [...new Set(currentOrder.map((id) => id.trim()).filter(Boolean))];
			submitting = false;
			formError = '';
			outcomeKey = null;
			outcomeOperationId = null;
		});
	});

	function toggle(id: string) {
		if (submitting) return;
		if (selected.includes(id)) {
			selected = selected.filter((value) => value !== id);
		} else {
			selected = [...selected, id];
		}
	}

	function move(index: number, delta: number) {
		const target = index + delta;
		if (submitting || target < 0 || target >= selected.length) return;
		const next = [...selected];
		[next[index], next[target]] = [next[target], next[index]];
		selected = next;
	}

	async function handleSubmit() {
		if (submitting) return;
		formError = '';
		outcomeKey = null;
		outcomeOperationId = null;
		const eligibility = validateBootOrderSelection(selected, candidates);
		if (eligibility) {
			formError = eligibility;
			return;
		}
		const validation = buildBootOrderPayload({
			vmId,
			orderedAttachmentIds: selected,
			expectedGeneration
		});
		if (!validation.ok) {
			formError = validation.error;
			return;
		}
		submitting = true;
		const token = getStoredToken() ?? undefined;
		try {
			await mutateWithRefresh(() => updateVmBootOrder(validation.payload, token), {
				patterns: ['vms:'],
				detailId: vmId,
				successMessage: 'Boot order update accepted',
				throwOnRefreshFailure: true,
				operation: bootOrderOperation(vmId, vmName)
			});
			open = false;
		} catch (err) {
			if (isMutationOutcomeError(err) && err.outcomePhase !== 'rejected') {
				outcomeKey = err.outcomeKey ?? null;
				outcomeOperationId = err.operationId ?? null;
			} else {
				formError =
					err instanceof Error && err.message ? err.message : 'Boot-order update failed';
			}
		} finally {
			submitting = false;
		}
	}
</script>

<Modal
	bind:open
	title="Edit boot order"
	description={`${BOOT_ORDER_NEXT_BOOT_LABEL} ordering for ${vmLabel}. The instance must be stopped.`}
	closeDisabled={submitting}
	width="wide"
>
	{#if outcome}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={vmLabel} />
	{:else}
		<div class="boot-order-body">
			<p class="hint" data-testid="boot-order-dialog-note">{BOOT_ORDER_NEXT_BOOT_NOTE}</p>
			<div class="field">
				<span class="form-label">Current order</span>
				{#if selected.length === 0}
					<p class="hint" data-testid="boot-order-empty-order">
						No explicit order selected; saving with nothing selected clears the boot-order hint and
						uses the runtime default.
					</p>
				{:else}
					<ol class="order-list" data-testid="boot-order-selected-list">
						{#each selected as id, index (id)}
							<li class="order-row">
								<span class="order-id"><code>{id}</code></span>
								<div class="order-actions">
									<button
										type="button"
										class="inline-action"
										disabled={submitting || index === 0}
										aria-label={`Move ${id} up`}
										onclick={() => move(index, -1)}>Up</button
									>
									<button
										type="button"
										class="inline-action"
										disabled={submitting || index === selected.length - 1}
										aria-label={`Move ${id} down`}
										onclick={() => move(index, 1)}>Down</button
									>
									<button
										type="button"
										class="inline-action inline-action-danger"
										disabled={submitting}
										aria-label={`Remove ${id} from boot order`}
										onclick={() => toggle(id)}>Remove</button
									>
								</div>
							</li>
						{/each}
					</ol>
				{/if}
			</div>
			<div class="field">
				<span class="form-label">Eligible attachments (storage and ISO media only)</span>
				{#if optionIds.length === 0}
					<p class="hint" data-testid="boot-order-no-candidates">
						No attached storage volumes or ISO media attachments are available.
					</p>
				{:else}
					<ul class="candidate-list">
						{#each optionIds as id (id)}
							<li class="candidate-row">
								<label class="candidate-label">
									<input
										type="checkbox"
										checked={selected.includes(id)}
										disabled={submitting}
										onchange={() => toggle(id)}
										data-testid={`boot-order-toggle-${id}`}
									/>
									<code>{id}</code>
									{#if !candidateSet.has(id)}
										<span class="stale-note">currently referenced, not attached</span>
									{/if}
								</label>
							</li>
						{/each}
					</ul>
				{/if}
				<p class="hint">
					Network/PXE entries are not eligible. Save with nothing selected to clear the explicit
					order.
				</p>
			</div>
			{#if formError}
				<div class="form-error" role="alert" data-testid="boot-order-error">{formError}</div>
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
				variant="primary"
				size="sm"
				loading={submitting}
				disabled={submitting}
				onclick={handleSubmit}
			>
				{selected.length === 0 ? 'Clear boot order' : 'Save boot order'}
			</Button>
		{/if}
	{/snippet}
</Modal>

<style>
	.boot-order-body { display: flex; flex-direction: column; gap: 1rem; }
	.field { display: flex; flex-direction: column; gap: 0.35rem; }
	.form-label { font-size: var(--chv-text-sm); font-weight: 500; color: var(--shell-text); }
	.hint { margin: 0; font-size: var(--chv-text-xs); color: var(--shell-text-muted); }
	.order-list, .candidate-list {
		margin: 0; padding: 0; list-style: none;
		display: flex; flex-direction: column; gap: 0.35rem;
	}
	.order-row, .candidate-row {
		display: flex; align-items: center; justify-content: space-between; gap: 0.75rem;
		padding: 0.4rem 0.6rem; border: 1px solid var(--shell-line); border-radius: var(--radius-xs);
	}
	.order-actions { display: inline-flex; gap: 0.35rem; }
	.candidate-label {
		display: inline-flex; align-items: center; gap: 0.5rem;
		font-size: var(--chv-text-sm); color: var(--shell-text);
	}
	.stale-note { font-size: var(--chv-text-xs); color: var(--color-warning); }
	.inline-action {
		height: 1.6rem; padding: 0 0.5rem; font-size: var(--chv-text-xs);
		color: var(--action-secondary-text); background: var(--action-secondary-bg);
		border: 1px solid var(--action-secondary-border); border-radius: var(--radius-xs); cursor: pointer;
	}
	.inline-action:disabled { cursor: not-allowed; opacity: 0.5; }
	.inline-action-danger { color: var(--color-danger); }
	.form-error {
		margin: 0; padding: 0.5rem 0.75rem; border: 1px solid var(--color-danger);
		border-radius: 0.3rem; background: var(--color-danger-light);
		color: var(--color-danger); font-size: var(--chv-text-sm);
	}
</style>

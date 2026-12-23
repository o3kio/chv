<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { updateVmMetadata } from '#lib/bff/vms.ts';
	import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import { vmOperationContext } from '#lib/webui/vm-operation-context.ts';
	import {
		buildMetadataUpdateRequest,
		createVmMetadataDraft,
		MAX_VM_DESCRIPTION_CHARS,
		MAX_VM_LABELS,
		type VmLabelRow
	} from '#lib/webui/vm-metadata.ts';
	import { untrack } from 'svelte';

	interface Props {
		open: boolean;
		vmId: string;
		vmName?: string;
		description?: string | null;
		labels?: Record<string, string>;
		desiredGeneration?: unknown;
	}

	let {
		open = $bindable(false),
		vmId,
		vmName = '',
		description = null,
		labels = {},
		desiredGeneration
	}: Props = $props();

	const ids = $props.id();
	let descriptionInput = $state('');
	let rows = $state<VmLabelRow[]>([]);
	let formError = $state('');
	let submitting = $state(false);
	let outcomeOperationId = $state<string | null>(null);
	let outcomeKey = $state<string | null>(null);

	const outcome = $derived(
		outcomeOperationId
			? operationOutcomes.byOperationId(outcomeOperationId)
			: operationOutcomes.byKey(outcomeKey)
	);
	const targetLabel = $derived(vmName.trim() || vmId);

	$effect(() => {
		if (open) {
			untrack(() => {
				const draft = createVmMetadataDraft({ description, labels });
				descriptionInput = draft.description;
				rows = draft.labels;
				formError = '';
				submitting = false;
				outcomeOperationId = null;
				outcomeKey = null;
			});
		}
	});

	function addRow() {
		if (rows.length >= MAX_VM_LABELS) return;
		rows = [...rows, { key: '', value: '' }];
	}

	function removeRow(index: number) {
		rows = rows.filter((_, idx) => idx !== index);
	}

	function updateRow(index: number, patch: Partial<VmLabelRow>) {
		rows = rows.map((row, idx) => (idx === index ? { ...row, ...patch } : row));
	}

	async function handleSubmit() {
		if (submitting) return;
		formError = '';
		outcomeOperationId = null;
		outcomeKey = null;
		const result = buildMetadataUpdateRequest(
			vmId,
			{ description, labels },
			{ description: descriptionInput, labels: rows },
			desiredGeneration
		);
		if (!result.ok) {
			formError = result.error;
			return;
		}

		submitting = true;
		try {
			const token = getStoredToken() ?? undefined;
			await mutateWithRefresh(() => updateVmMetadata(result.request, token), {
				patterns: ['vms:'],
				detailId: vmId,
				successMessage: `Metadata update of ${targetLabel} accepted`,
				throwOnRefreshFailure: true,
				operation: vmOperationContext('metadata', { id: vmId, name: targetLabel })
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
				formError = err instanceof Error && err.message ? err.message : 'Metadata update failed';
			}
		} finally {
			submitting = false;
		}
	}
</script>

<Modal
	bind:open
	title="Edit metadata"
	description="Description and labels are applied without restarting or touching the instance."
	closeDisabled={submitting}
>
	{#if outcome}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={targetLabel} />
	{:else}
		<form
			class="metadata-form"
			onsubmit={(event) => {
				event.preventDefault();
				void handleSubmit();
			}}
		>
			<div class="field">
				<label class="form-label" for={`${ids}-description`}>Description</label>
				<input
					id={`${ids}-description`}
					class="form-input"
					type="text"
					maxlength={MAX_VM_DESCRIPTION_CHARS}
					value={descriptionInput}
					oninput={(event) => (descriptionInput = event.currentTarget.value)}
					disabled={submitting}
					placeholder="Optional description"
				/>
				<p class="field-hint">Leave empty to clear. Single line, up to {MAX_VM_DESCRIPTION_CHARS} printable characters.</p>
			</div>

			<fieldset class="labels-fieldset">
				<legend class="form-label">Labels</legend>
				{#if rows.length === 0}
					<p class="field-hint">No labels are assigned to this instance.</p>
				{/if}
				{#each rows as row, index (index)}
					<div class="label-row">
						<input
							class="form-input"
							type="text"
							aria-label={`Label key ${index + 1}`}
							value={row.key}
							oninput={(event) => updateRow(index, { key: event.currentTarget.value })}
							disabled={submitting}
							placeholder="key"
						/>
						<input
							class="form-input"
							type="text"
							aria-label={`Label value ${index + 1}`}
							value={row.value}
							oninput={(event) => updateRow(index, { value: event.currentTarget.value })}
							disabled={submitting}
							placeholder="value"
						/>
						<Button
							type="button"
							variant="secondary"
							size="sm"
							disabled={submitting}
							aria-label={`Remove label ${index + 1}`}
							onclick={() => removeRow(index)}
						>
							Remove
						</Button>
					</div>
				{/each}
				<div class="labels-footer">
					<Button
						type="button"
						variant="secondary"
						size="sm"
						disabled={submitting || rows.length >= MAX_VM_LABELS}
						onclick={addRow}
					>
						Add label
					</Button>
					<span class="field-hint">Up to {MAX_VM_LABELS} labels. Keys: letters, digits, . _ - /</span>
				</div>
			</fieldset>

			{#if formError}
				<div class="form-error" role="alert" data-testid="metadata-edit-error">{formError}</div>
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
				onclick={handleSubmit}
			>
				Save
			</Button>
		{/if}
	{/snippet}
</Modal>

<style>
	.metadata-form, .field, .labels-fieldset {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}
	.field, .labels-fieldset { gap: 0.25rem; }
	.labels-fieldset { border: 0; margin: 0; padding: 0; min-width: 0; }
	.form-label { display: block; font-size: var(--chv-text-sm); font-weight: 500; color: var(--shell-text); }
	.form-input {
		width: 100%; min-width: 0; padding: 0.5rem 0.75rem; font-size: var(--chv-text-sm);
		color: var(--shell-text); background: var(--content-surface);
		border: 1px solid var(--content-control-border); border-radius: 0.35rem; outline: none;
	}
	.form-input:focus { border-color: var(--shell-accent); box-shadow: 0 0 0 2px var(--shell-accent-soft); }
	.label-row {
		display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) auto;
		gap: 0.5rem; align-items: center;
	}
	.labels-footer { display: flex; flex-wrap: wrap; align-items: center; gap: 0.5rem; }
	.field-hint { margin: 0; font-size: var(--chv-text-xs); color: var(--shell-text-muted); }
	.form-error {
		padding: 0.5rem 0.75rem; border: 1px solid var(--color-danger); border-radius: 0.3rem;
		background: var(--color-danger-light); color: var(--color-danger); font-size: var(--chv-text-sm);
	}
</style>

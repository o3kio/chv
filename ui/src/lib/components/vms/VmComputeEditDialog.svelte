<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { resizeVm } from '#lib/bff/vms.ts';
	import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import {
		MEMORY_INPUT_BOUNDS,
		MEMORY_UNITS,
		memoryInputFromSummary,
		parseCpuCount,
		validateComputeChange,
		type MemoryUnit
	} from '#lib/webui/vm-hardware.ts';
	import { untrack } from 'svelte';

	interface Props {
		open: boolean;
		vmId: string;
		vmName?: string;
		cpu: string;
		memory: string;
		desiredGeneration?: unknown;
	}

	let {
		open = $bindable(false),
		vmId,
		vmName = '',
		cpu,
		memory,
		desiredGeneration
	}: Props = $props();

	const ids = $props.id();
	let cpuInput = $state('');
	let memoryQuantity = $state('');
	let memoryUnit = $state<MemoryUnit>('GiB');
	let formError = $state('');
	let submitting = $state(false);
	let outcomeOperationId = $state<string | null>(null);
	let outcomeKey = $state<string | null>(null);

	const outcome = $derived(
		outcomeOperationId
			? operationOutcomes.byOperationId(outcomeOperationId)
			: operationOutcomes.byKey(outcomeKey)
	);
	const memoryBounds = $derived(MEMORY_INPUT_BOUNDS[memoryUnit]);
	const targetLabel = $derived(vmName.trim() || vmId);

	$effect(() => {
		if (open) {
			untrack(() => {
				const cpuCount = parseCpuCount(cpu);
				cpuInput = cpuCount === null ? '' : String(cpuCount);
				const memoryInput = memoryInputFromSummary(memory);
				memoryQuantity = memoryInput.quantity;
				memoryUnit = memoryInput.unit;
				formError = '';
				submitting = false;
				outcomeOperationId = null;
				outcomeKey = null;
			});
		}
	});

	async function handleSubmit() {
		if (submitting) return;
		formError = '';
		outcomeOperationId = null;
		outcomeKey = null;
		const validation = validateComputeChange(
			vmId,
			{ cpu, memory },
			{ cpu: cpuInput, memoryQuantity, memoryUnit },
			desiredGeneration
		);
		if (!validation.ok) {
			formError = validation.error;
			return;
		}
		const payload = validation.payload;

		submitting = true;
		try {
			const token = getStoredToken() ?? undefined;
			await mutateWithRefresh(() => resizeVm(payload, token), {
				patterns: ['vms:'],
				detailId: vmId,
				successMessage: `Resize of ${targetLabel} accepted`,
				throwOnRefreshFailure: true,
				// No fixed errorMessage: mutateWithRefresh must retain the server's
				// rejection detail in the toast/outcome for the inline error.
				operation: {
					action: 'ResizeVm',
					actionLabel: 'Resize instance',
					targetKind: 'vm',
					targetId: vmId,
					targetLabel,
					pendingNote: 'The new CPU/memory allocation is applied only after the task completes.',
					expectOperationReference: true
				}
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
				formError = err instanceof Error && err.message ? err.message : 'Compute resize failed';
			}
		} finally {
			submitting = false;
		}
	}
</script>

<Modal
	bind:open
	title="Edit compute"
	description="The instance must be stopped. New CPU and memory values take effect at next boot."
	closeDisabled={submitting}
>
	{#if outcome}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={targetLabel} />
	{:else}
		<form
			class="compute-form"
			onsubmit={(event) => {
				event.preventDefault();
				void handleSubmit();
			}}
		>
			<div class="field">
				<label class="form-label" for={`${ids}-vcpu`}>vCPU</label>
				<input
					id={`${ids}-vcpu`}
					class="form-input"
					type="number"
					min="1"
					step="1"
					value={cpuInput}
					oninput={(event) => (cpuInput = event.currentTarget.value)}
					disabled={submitting}
				/>
			</div>
			<div class="field">
				<label class="form-label" for={`${ids}-memory`}>Memory</label>
				<div class="memory-row">
					<input
						id={`${ids}-memory`}
						class="form-input"
						type="number"
						min={memoryBounds.min}
						max={memoryBounds.max}
						step="any"
						value={memoryQuantity}
						oninput={(event) => (memoryQuantity = event.currentTarget.value)}
						disabled={submitting}
					/>
					<select
						class="form-input unit-select"
						aria-label="Memory unit"
						value={memoryUnit}
						onchange={(event) => (memoryUnit = event.currentTarget.value as MemoryUnit)}
						disabled={submitting}
					>
						{#each MEMORY_UNITS as unit}
							<option value={unit}>{unit}</option>
						{/each}
					</select>
				</div>
				<p class="field-hint">Allowed range: 1 byte to 1 TiB (1024 GiB).</p>
			</div>
			{#if formError}
				<div class="form-error" role="alert" data-testid="compute-edit-error">{formError}</div>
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
	.compute-form {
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
		display: block;
		font-size: var(--chv-text-sm);
		font-weight: 500;
		color: var(--shell-text);
	}

	.memory-row {
		display: flex;
		gap: 0.5rem;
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
		transition:
			border-color 0.15s,
			box-shadow 0.15s;
	}

	.unit-select {
		width: auto;
		min-width: 5.5rem;
	}

	.form-input:focus {
		border-color: var(--shell-accent);
		box-shadow: 0 0 0 2px var(--shell-accent-soft);
	}

	.field-hint {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}

	.form-error {
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--color-danger);
		border-radius: 0.3rem;
		background: var(--color-danger-light);
		color: var(--color-danger);
		font-size: var(--chv-text-sm);
	}
</style>

<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { resizeVm } from '#lib/bff/vms.ts';
	import { isMutationOutcomeError, mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import {
		buildResizeVmPayload,
		formatMemoryGibInput,
		parseCpuCount,
		validateComputeInput
	} from '#lib/webui/vm-hardware.ts';
	import { untrack } from 'svelte';

	interface Props {
		open: boolean;
		vmId: string;
		vmName?: string;
		cpu: string;
		memory: string;
		desiredGeneration?: number;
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
	let memoryGibInput = $state('');
	let formError = $state<string | null>(null);
	let submitting = $state(false);

	$effect(() => {
		if (open) {
			untrack(() => {
				const cpuCount = parseCpuCount(cpu);
				cpuInput = cpuCount === null ? '' : String(cpuCount);
				memoryGibInput = formatMemoryGibInput(memory);
				formError = null;
				submitting = false;
			});
		}
	});

	async function handleSubmit() {
		if (submitting) return;
		formError = null;
		const parsed = validateComputeInput(cpuInput, memoryGibInput);
		if (!parsed.ok) {
			formError = parsed.error;
			return;
		}
		const payload = buildResizeVmPayload(
			vmId,
			parsed.cpuCount,
			parsed.memoryBytes,
			desiredGeneration
		);
		if (!payload) {
			formError =
				'The control plane did not report a valid desired generation. Refresh the instance and try again.';
			return;
		}

		submitting = true;
		try {
			const token = getStoredToken() ?? undefined;
			const targetLabel = vmName.trim() || vmId;
			await mutateWithRefresh(() => resizeVm(payload, token), {
				patterns: ['vms:'],
				detailId: vmId,
				successMessage: `Resize of ${targetLabel} accepted`,
				errorMessage: 'Compute resize failed',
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
			// Error already toasted by mutateWithRefresh; retain dialog context.
			if (!isMutationOutcomeError(err) || err.outcomePhase === 'rejected') {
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
				bind:value={cpuInput}
				disabled={submitting}
			/>
		</div>
		<div class="field">
			<label class="form-label" for={`${ids}-memory`}>Memory (GiB)</label>
			<input
				id={`${ids}-memory`}
				class="form-input"
				type="number"
				min="0.0625"
				step="any"
				bind:value={memoryGibInput}
				disabled={submitting}
			/>
		</div>
		{#if formError}
			<div class="form-error" role="alert" data-testid="compute-edit-error">{formError}</div>
		{/if}
	</form>
	{#snippet footer()}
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

	.form-input:focus {
		border-color: var(--shell-accent);
		box-shadow: 0 0 0 2px var(--shell-accent-soft);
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

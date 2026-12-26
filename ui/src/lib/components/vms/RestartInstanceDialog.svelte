<script lang="ts">
	import Modal from '../primitives/Modal.svelte';
	import { RotateCcw } from 'lucide-svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import type { OperationOutcomeEntry } from '#lib/stores/operation-outcome.svelte.ts';

	interface Props {
		open?: boolean;
		instanceName: string;
		instanceId?: string;
		outcome?: OperationOutcomeEntry | null;
		error?: string;
		pending?: boolean;
		disabledReason?: string;
		onConfirm: () => void | boolean | Promise<void | boolean>;
		onCancel: () => void;
	}

	let {
		open = $bindable(false),
		instanceName,
		instanceId,
		outcome = null,
		error = '',
		pending = false,
		disabledReason = '',
		onConfirm,
		onCancel
	}: Props = $props();

	let isProcessing = $state(false);
	const normalizedDisabledReason = $derived(disabledReason.trim());
	const confirmDisabled = $derived(
		isProcessing || pending || Boolean(normalizedDisabledReason)
	);
	const confirmationBlockedReason = $derived.by(() => {
		if (normalizedDisabledReason) {
			return normalizedDisabledReason.endsWith('.')
				? normalizedDisabledReason
				: `${normalizedDisabledReason}.`;
		}
		if (pending) return 'Restart is already in progress.';
		return '';
	});

	async function handleConfirm() {
		if (confirmDisabled) return;
		isProcessing = true;
		try {
			await onConfirm();
		} finally {
			isProcessing = false;
		}
	}

	function handleCancel() {
		if (isProcessing) return;
		onCancel();
	}

	$effect(() => {
		if (!open) isProcessing = false;
	});
</script>

<Modal bind:open closeDisabled={isProcessing} onClose={handleCancel}>
	{#snippet header({ titleId })}
		<div class="flex items-center gap-3">
			<RotateCcw class="h-5 w-5 text-warning" aria-hidden="true" />
			<h2 id={titleId} class="text-base font-semibold text-(--shell-text)">
				Restart instance "{instanceName}"?
			</h2>
		</div>
	{/snippet}

	<div class="space-y-2.5">
		<div class="flex items-start gap-2 rounded-sm border border-warning/20 bg-(--color-warning-light) p-2.5">
			<RotateCcw class="h-5 w-5 shrink-0 mt-0.5 text-(--color-warning-dark)" aria-hidden="true" />
			<div>
				<p class="text-sm font-medium text-(--shell-text)">VMM-level restart (RebootVm)</p>
				<p class="mt-1 text-sm text-(--shell-text-secondary)">
					This requests a hypervisor/VMM-level restart of the instance (RebootVm). A running guest
					may be interrupted, and in-flight guest work may be lost.
				</p>
			</div>
		</div>

		<p class="text-sm text-(--shell-text-secondary)">
			This is not Ctrl-Alt-Del: no keyboard reset sequence is sent to the guest or over the
			serial console. The request uses the audited VM restart mutation and is tracked as a task.
		</p>
		<p class="text-sm text-(--shell-text-secondary)">
			Instance <strong>{instanceName}</strong>
			{#if instanceId}<span class="ml-1 font-mono text-xs text-(--shell-text-muted)">ID {instanceId}</span>{/if}
			will be restarted at the VMM level. The serial console may disconnect while the instance restarts.
		</p>

		{#if error}
			<div class="rounded-sm border border-danger/30 bg-(--color-danger-light) p-2.5 text-sm text-(--color-danger-dark)" role="alert" data-testid="restart-dialog-error">
				{error}
			</div>
		{/if}
		{#if !isProcessing && confirmDisabled && confirmationBlockedReason}
			<p
				class="rounded-sm border border-warning/30 bg-(--color-warning-light) p-2.5 text-sm text-(--shell-text-secondary)"
				role="status"
				data-testid="restart-dialog-disabled-reason"
			>
				Restart confirmation unavailable: {confirmationBlockedReason}
			</p>
		{/if}
		{#if outcome}
			<OperationOutcomeNotice entry={outcome} fallbackTarget={instanceName} />
		{/if}
	</div>

	{#snippet footer()}
		<Button variant="secondary" size="sm" onclick={handleCancel} disabled={isProcessing}>Cancel</Button>
		<Button
			variant="danger"
			size="sm"
			loading={isProcessing}
			disabled={confirmDisabled}
			onclick={handleConfirm}
			ariaLabel="Restart instance {instanceName}"
		>
			{isProcessing ? 'Requesting restart…' : 'Restart instance'}
		</Button>
	{/snippet}
</Modal>

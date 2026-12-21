<script lang="ts">
	import Modal from '../primitives/Modal.svelte';
	import { AlertCircle } from 'lucide-svelte';
	import Button from '#lib/components/primitives/Button.svelte';

	interface Props {
		open?: boolean;
		instanceName: string;
		instanceId?: string;
		onConfirm: () => void | boolean | Promise<void | boolean>;
		onCancel: () => void;
	}

	let {
		open = $bindable(false),
		instanceName,
		instanceId,
		onConfirm,
		onCancel
	}: Props = $props();

	let isProcessing = $state(false);

	async function handleConfirm() {
		if (isProcessing) return;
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
			<AlertCircle class="h-5 w-5 text-warning" aria-hidden="true" />
			<h2 id={titleId} class="text-base font-semibold text-(--shell-text)">
				Power off instance "{instanceName}"?
			</h2>
		</div>
	{/snippet}

	<div class="space-y-2.5">
		<div class="flex items-start gap-2 rounded-sm border border-warning/20 bg-(--color-warning-light) p-2.5">
			<AlertCircle class="h-5 w-5 shrink-0 mt-0.5 text-(--color-warning-dark)" aria-hidden="true" />
			<div>
				<p class="text-sm font-medium text-(--shell-text)">Forced hard stop</p>
				<p class="mt-1 text-sm text-(--shell-text-secondary)">
					Power Off immediately stops the VM without a graceful guest shutdown and may cause data
					loss. Use Shutdown for a graceful guest stop.
				</p>
			</div>
		</div>

		<p class="text-sm text-(--shell-text-secondary)">
			Instance <strong>{instanceName}</strong>
			{#if instanceId}<span class="ml-1 font-mono text-xs text-(--shell-text-muted)">ID {instanceId}</span>{/if}
			will be forcefully stopped. Volumes remain attached and are not deleted.
		</p>
	</div>

	{#snippet footer()}
		<Button variant="secondary" size="sm" onclick={handleCancel} disabled={isProcessing}>Cancel</Button>
		<Button
			variant="danger"
			size="sm"
			loading={isProcessing}
			disabled={isProcessing}
			onclick={handleConfirm}
			ariaLabel="Power off instance {instanceName}"
		>
			{isProcessing ? 'Powering off…' : 'Power Off'}
		</Button>
	{/snippet}
</Modal>

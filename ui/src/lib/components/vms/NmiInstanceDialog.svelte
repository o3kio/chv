<script lang="ts">
	import Modal from '../primitives/Modal.svelte';
	import { AlertTriangle } from 'lucide-svelte';
	import Button from '#lib/components/primitives/Button.svelte';

	interface Props {
		open?: boolean;
		instanceName: string;
		instanceId: string;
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
			<AlertTriangle class="h-5 w-5 text-danger" aria-hidden="true" />
			<h2 id={titleId} class="text-base font-semibold text-(--shell-text)">
				Inject NMI into instance "{instanceName}"?
			</h2>
		</div>
	{/snippet}

	<div class="space-y-2.5">
		<div class="flex items-start gap-2 rounded-sm border border-danger/20 bg-(--color-danger-light) p-2.5">
			<AlertTriangle class="h-5 w-5 shrink-0 mt-0.5 text-(--color-danger-dark)" aria-hidden="true" />
			<div>
				<p class="text-sm font-medium text-(--shell-text)">This may crash the guest OS</p>
				<p class="mt-1 text-sm text-(--shell-text-secondary)">
					NMI injection is a diagnostic side effect. It does not reboot, stop, or recover the VM
					automatically, and the guest may not react or survive.
				</p>
			</div>
		</div>

		<p class="text-sm text-(--shell-text-secondary)">
			Advanced / Diagnostics action for <strong>{instanceName}</strong>
			<span class="ml-1 font-mono text-xs text-(--shell-text-muted)">ID {instanceId}</span>.
			Confirm only when diagnosing a running guest.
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
			ariaLabel="Inject NMI into instance {instanceName}"
		>
			{isProcessing ? 'Injecting NMI…' : 'Inject NMI'}
		</Button>
	{/snippet}
</Modal>

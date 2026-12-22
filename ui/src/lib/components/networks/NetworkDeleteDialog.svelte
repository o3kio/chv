<script lang="ts">
	import Modal from '#lib/components/primitives/Modal.svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import { AlertTriangle } from 'lucide-svelte';

	interface Props {
		open?: boolean;
		networkName: string;
		networkId: string;
		submitting?: boolean;
		error?: string | null;
		onConfirm: () => void | Promise<void>;
		onCancel: () => void;
	}

	let {
		open = $bindable(false),
		networkName,
		networkId,
		submitting = false,
		error = null,
		onConfirm,
		onCancel
	}: Props = $props();

	const label = $derived(networkName.trim() || networkId);

	function handleCancel() {
		if (submitting) return;
		open = false;
		onCancel();
	}
</script>

<Modal
	bind:open
	closeDisabled={submitting}
	onClose={handleCancel}
	initialFocus="#network-delete-cancel"
>
	{#snippet header({ titleId })}
		<div class="flex items-center gap-3">
			<AlertTriangle class="h-5 w-5 text-danger" aria-hidden="true" />
			<h2 id={titleId} class="text-base font-semibold text-(--shell-text)">
				Delete network "{label}"?
			</h2>
		</div>
	{/snippet}

	<div class="space-y-2.5">
		<p class="text-sm text-(--shell-text-secondary)">
			This permanently deletes the network. Instances attached to this network must be detached
			first; the control plane refuses deletion while any instance is still attached.
		</p>
		<div class="rounded-sm border border-(--shell-line) bg-(--shell-surface-muted) p-2.5">
			<p class="mb-1 text-xs font-medium uppercase tracking-wider text-(--shell-text-muted)">
				Target
			</p>
			<p class="text-sm text-(--shell-text)">
				<span class="font-semibold">{label}</span>
				<span class="ml-2 font-mono text-xs text-(--shell-text-muted)">ID {networkId}</span>
			</p>
		</div>
		{#if error}
			<div
				role="alert"
				data-testid="network-delete-error"
				class="rounded-sm border border-(--color-danger) bg-(--color-danger-light) p-2.5 text-sm text-(--color-danger)"
			>
				{error}
			</div>
		{/if}
	</div>

	{#snippet footer()}
		<Button
			id="network-delete-cancel"
			variant="secondary"
			size="sm"
			onclick={handleCancel}
			disabled={submitting}
		>
			Cancel
		</Button>
		<Button
			variant="danger"
			size="sm"
			loading={submitting}
			disabled={submitting}
			onclick={onConfirm}
			ariaLabel="Confirm delete network {label}"
		>
			{submitting ? 'Deleting…' : 'Delete network'}
		</Button>
	{/snippet}
</Modal>

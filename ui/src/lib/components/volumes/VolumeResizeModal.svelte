<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import FormField from '#lib/components/shared/FormField.svelte';
	import Input from '#lib/components/primitives/TextInput.svelte';

	interface Props {
		open: boolean;
		currentBytes: number;
		currentSizeLabel: string;
		onResize: (newBytes: number) => void;
	}

	let {
		open = $bindable(false),
		currentBytes,
		currentSizeLabel,
		onResize
	}: Props = $props();

	let resizeSizeGb = $state(10);
	let resizeError = $state('');

	$effect(() => {
		if (open) {
			resizeSizeGb = currentBytes > 0 ? Math.ceil(currentBytes / (1024 * 1024 * 1024)) : 10;
			resizeError = '';
		}
	});

	function handleResize() {
		if (resizeSizeGb < 1) {
			resizeError = 'Size must be at least 1 GiB';
			return;
		}
		const newBytes = resizeSizeGb * 1024 * 1024 * 1024;
		if (newBytes <= currentBytes) {
			resizeError = 'New size must be larger than current size';
			return;
		}
		open = false;
		onResize(newBytes);
	}
</script>

<Modal bind:open title="Resize Volume">
	{#snippet children()}
		<div class="modal-body">
			<p class="modal-desc">Current size: <strong>{currentSizeLabel}</strong>. Enter the new size below.</p>
			<FormField label="New size (GiB)" required error={resizeError}>
				<Input type="number" bind:value={resizeSizeGb} min={1} />
			</FormField>
		</div>
	{/snippet}
	{#snippet footer()}
		<div class="modal-footer">
			<Button variant="secondary" size="sm" onclick={() => (open = false)}>Cancel</Button>
			<Button variant="primary" size="sm" onclick={handleResize}>Resize</Button>
		</div>
	{/snippet}
</Modal>

<style>
	.modal-body {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.modal-desc {
		font-size: 0.875rem;
		color: var(--color-muted);
	}

	.modal-footer {
		display: flex;
		justify-content: flex-end;
		gap: 0.5rem;
	}
</style>

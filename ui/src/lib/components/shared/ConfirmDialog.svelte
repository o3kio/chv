<script lang="ts">
	import Modal from '#lib/components/primitives/Modal.svelte';
	import { AlertTriangle } from 'lucide-svelte';

	interface Props {
		open?: boolean;
		title: string;
		description: string;
		confirmText?: string;
		cancelText?: string;
		variant?: 'danger' | 'primary';
		onConfirm: () => void;
		onCancel?: () => void;
	}

	let {
		open = $bindable(false),
		title,
		description,
		confirmText = 'Confirm',
		cancelText = 'Cancel',
		variant = 'danger',
		onConfirm,
		onCancel
	}: Props = $props();

	let confirmButtonRef = $state<HTMLButtonElement | null>(null);

	function handleConfirm() {
		open = false;
		onConfirm();
	}

	function handleCancel() {
		open = false;
		onCancel?.();
	}

	// Focus the confirm button when modal opens
	$effect(() => {
		if (open) {
			requestAnimationFrame(() => {
				confirmButtonRef?.focus();
			});
		}
	});

	const confirmButtonClasses = {
		danger: 'border border-(--action-danger-bg) text-(--color-danger) hover:bg-(--content-hover) focus:ring-(--color-danger)/30',
		primary: 'bg-(--action-primary-bg) text-(--action-primary-text) hover:bg-(--action-primary-bg-hover) focus:ring-(--color-primary)/30'
	};
</script>

<Modal bind:open closeOnBackdrop={true} onClose={handleCancel}>
	{#snippet header()}
		<div class="flex items-center gap-3">
			{#if variant === 'danger'}
				<AlertTriangle class="h-5 w-5 text-warning" aria-hidden="true" />
			{/if}
			<h2 id="modal-title" class="text-base font-semibold text-ink">{title}</h2>
		</div>
	{/snippet}

	<p class="text-sm text-muted">{description}</p>

	{#snippet footer()}
		<button
			type="button"
			onclick={handleCancel}
			class="px-4 py-2 rounded-sm border border-(--content-control-border) text-(--content-text) bg-(--content-surface) hover:bg-(--content-hover) transition-colors"
		>
			{cancelText}
		</button>
		<button
			bind:this={confirmButtonRef}
			type="button"
			onclick={handleConfirm}
			class="px-4 py-2 rounded-sm font-medium transition-colors focus:outline-hidden focus:ring-2 focus:ring-offset-1 {confirmButtonClasses[variant]}"
		>
			{confirmText}
		</button>
	{/snippet}
</Modal>

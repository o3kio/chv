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

	let confirmText = $state('');
	let isDeleting = $state(false);

	const trimmedConfirm = $derived(confirmText.trim());
	const canDelete = $derived(trimmedConfirm === instanceName);
	const confirmHint = $derived(
		isDeleting
			? 'Delete request in progress…'
			: !trimmedConfirm
				? 'Enter the exact instance name to enable deletion.'
				: !canDelete
					? 'The confirmation text does not match the instance name.'
					: ''
	);

	async function handleConfirm() {
		if (!canDelete || isDeleting) return;
		isDeleting = true;
		try {
			const result = await onConfirm();
			if (result !== false) confirmText = '';
		} finally {
			isDeleting = false;
		}
	}

	function handleCancel() {
		if (isDeleting) return;
		confirmText = '';
		onCancel();
	}

	$effect(() => {
		if (!open) {
			confirmText = '';
			isDeleting = false;
		}
	});
</script>

<Modal bind:open closeDisabled={isDeleting} onClose={handleCancel}>
	{#snippet header({ titleId })}
		<div class="flex items-center gap-3">
			<AlertTriangle class="h-5 w-5 text-danger" aria-hidden="true" />
			<h2 id={titleId} class="text-base font-semibold text-(--shell-text)">
				Delete instance "{instanceName}"?
			</h2>
		</div>
	{/snippet}

	<div class="space-y-2.5">
		<p class="text-sm text-(--shell-text-secondary)">
			This removes the instance from active inventory and detaches its disks. Deleting an instance does
			not delete its volumes or their data.
		</p>

		<div class="rounded-sm border border-(--shell-line) bg-(--shell-surface-muted) p-2.5">
			<p class="mb-1 text-xs font-medium uppercase tracking-wider text-(--shell-text-muted)">
				Target
			</p>
			<p class="text-sm text-(--shell-text)">
				<span class="font-semibold">{instanceName}</span>
				<span class="ml-2 font-mono text-xs text-(--shell-text-muted)">ID {instanceId}</span>
			</p>
		</div>

		<div class="rounded-sm border border-(--shell-line) bg-(--shell-surface-muted) p-2.5">
			<p class="mb-2 text-xs font-medium uppercase tracking-wider text-(--shell-text-muted)">
				Removed from service
			</p>
			<ul class="space-y-1 text-sm text-(--shell-text)">
				<li class="flex items-center gap-2">
					<span class="h-1 w-1 rounded-full bg-danger" aria-hidden="true"></span>
					Instance configuration and runtime state
				</li>
				<li class="flex items-center gap-2">
					<span class="h-1 w-1 rounded-full bg-danger" aria-hidden="true"></span>
					Network attachments and guest DHCP reservation
				</li>
			</ul>
		</div>

		<div class="rounded-sm border border-(--shell-line) bg-(--shell-surface-muted) p-2.5">
			<p class="mb-2 text-xs font-medium uppercase tracking-wider text-(--shell-text-muted)">
				Retained after delete
			</p>
			<ul class="space-y-1 text-sm text-(--shell-text)">
				<li class="flex items-center gap-2">
					<span class="h-1 w-1 rounded-full bg-success" aria-hidden="true"></span>
					Attached volumes and disks stay intact until you explicitly delete them
				</li>
				<li class="flex items-center gap-2">
					<span class="h-1 w-1 rounded-full bg-success" aria-hidden="true"></span>
					Instance identity and audit record remain as a retry/idempotency tombstone
				</li>
			</ul>
			<p class="mt-2 text-xs text-(--shell-text-muted)">
				If the delete operation fails, the instance remains visible for retry. There is no automatic
				rollback after a successful delete; remove retained volumes explicitly when their data is no
				longer needed.
			</p>
		</div>

		<div class="space-y-1.5 border-t border-(--shell-line) pt-2">
			<p class="text-sm text-(--shell-text-secondary)">
				To confirm, type
				<code class="rounded-sm border border-(--shell-line) bg-(--shell-surface-muted) px-1.5 py-0.5 font-mono text-xs">{instanceName}</code>
				below:
			</p>
			<input
				type="text"
				bind:value={confirmText}
				disabled={isDeleting}
				placeholder={`Type "${instanceName}" to confirm`}
				class="w-full rounded-sm border border-(--shell-line) bg-(--shell-surface) px-2 py-1.5 text-sm text-(--shell-text) placeholder:text-(--shell-text-muted) focus:border-primary focus:ring-2 focus:ring-primary/30 focus:outline-hidden"
				aria-label="Type instance name to confirm deletion"
			/>
			{#if confirmHint}
				<p class="text-xs text-(--shell-text-muted)" role="status">{confirmHint}</p>
			{/if}
		</div>
	</div>

	{#snippet footer()}
		<Button variant="secondary" size="sm" onclick={handleCancel} disabled={isDeleting}>Cancel</Button>
		<Button
			variant="danger"
			size="sm"
			disabled={!canDelete || isDeleting}
			loading={isDeleting}
			onclick={handleConfirm}
			ariaLabel="Delete instance {instanceName}"
		>
			{isDeleting ? 'Deleting…' : 'Delete Instance'}
		</Button>
	{/snippet}
</Modal>

<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import { createSnapshot } from '#lib/bff/snapshots.ts';
	import { getStoredToken } from '#lib/api/client.ts';
	import { toast } from '#lib/stores/toast.svelte.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { Camera, MemoryStick, LoaderCircle } from 'lucide-svelte';

	interface Props {
		open: boolean;
		vmId: string;
		onCreated?: () => void | Promise<void>;
	}

	let { open = $bindable(false), vmId, onCreated }: Props = $props();

	let createName = $state('');
	let createDescription = $state('');
	let createIncludesMemory = $state(false);
	let createSubmitting = $state(false);

	async function handleCreate() {
		if (!createName.trim()) {
			toast.error('Snapshot name is required');
			return;
		}
		createSubmitting = true;
		try {
			const token = getStoredToken() ?? undefined;
			await mutateWithRefresh(
				() => createSnapshot({ vm_id: vmId, name: createName.trim() }, token),
				{
					patterns: ['vms:'],
					throwOnRefreshFailure: true,
					errorMessage: 'Snapshot creation failed',
					onSuccess: () => onCreated?.(),
					operation: {
						action: 'CreateSnapshot',
						actionLabel: 'Create snapshot',
						targetKind: 'vm',
						targetId: vmId,
						targetLabel: `${vmId} (${createName.trim()})`,
						pendingNote: 'The snapshot is not available until the task completes.',
						expectOperationReference: true
					}
				}
			);
			open = false;
			createName = '';
			createDescription = '';
			createIncludesMemory = false;
		} catch {
			// Error already toasted by mutateWithRefresh
		} finally {
			createSubmitting = false;
		}
	}
</script>

<Modal bind:open title="Create Snapshot">
	<div class="space-y-4">
		<div class="space-y-1">
			<label for="snap-name" class="form-label">Name</label>
			<input
				id="snap-name"
				type="text"
				bind:value={createName}
				placeholder="e.g. pre-upgrade"
				class="form-input"
				onkeydown={(e) => {
					if (e.key === 'Enter' && createName.trim() && !createSubmitting) {
						e.preventDefault();
						handleCreate();
					}
				}}
			/>
		</div>
		<div class="space-y-1">
			<label for="snap-desc" class="form-label">Description</label>
			<textarea
				id="snap-desc"
				bind:value={createDescription}
				placeholder="Optional description"
				rows={3}
				class="form-input"
			></textarea>
		</div>
		<label class="flex items-center gap-2 text-sm text-ink cursor-pointer">
			<input type="checkbox" bind:checked={createIncludesMemory} class="rounded-sm border-line" />
			<MemoryStick size={14} />
			Include memory state
		</label>
	</div>
	{#snippet footer()}
		<Button type="button" variant="secondary" size="sm" onclick={() => (open = false)}>
			Cancel
		</Button>
		<Button
			type="button"
			variant="primary"
			size="sm"
			disabled={createSubmitting || !createName.trim()}
			onclick={handleCreate}
		>
			{#if createSubmitting}
				<span class="animate-spin"><LoaderCircle size={14} /></span>
			{/if}
			Create Snapshot
		</Button>
	{/snippet}
</Modal>

<style>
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

	.space-y-1 {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}

	.space-y-4 {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.flex {
		display: flex;
	}

	.items-center {
		align-items: center;
	}

	.gap-2 {
		gap: 0.5rem;
	}

	.cursor-pointer {
		cursor: pointer;
	}

	.text-sm {
		font-size: var(--chv-text-sm);
	}

	.text-ink {
		color: var(--shell-text);
	}

	.border-line {
		border-color: var(--shell-line);
	}

	.animate-spin {
		animation: spin 1s linear infinite;
	}

	@keyframes spin {
		from {
			transform: rotate(0deg);
		}
		to {
			transform: rotate(360deg);
		}
	}
</style>

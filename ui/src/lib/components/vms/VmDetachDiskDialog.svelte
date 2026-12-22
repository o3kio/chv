<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { mutateVolume } from '#lib/bff/volumes.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { buildDetachVolumePayload } from '#lib/webui/vm-disks.ts';
	import { untrack } from 'svelte';

	interface Props {
		open: boolean;
		vmId: string;
		vmName?: string;
		volumeId: string;
		volumeName: string;
	}

	let {
		open = $bindable(false),
		vmId,
		vmName = '',
		volumeId,
		volumeName
	}: Props = $props();

	let submitting = $state(false);
	let formError = $state('');

	const vmLabel = $derived(vmName.trim() || vmId);
	const label = $derived(volumeName.trim() || volumeId);

	$effect(() => {
		if (open) {
			untrack(() => {
				submitting = false;
				formError = '';
			});
		}
	});

	async function handleDetach() {
		if (submitting) return;
		formError = '';
		submitting = true;
		const token = getStoredToken() ?? undefined;
		try {
			await mutateWithRefresh(
				() => mutateVolume(buildDetachVolumePayload(volumeId, vmId), token),
				{
					patterns: ['volumes:', 'vms:'],
					detailId: vmId,
					successMessage: `Detach volume ${label} accepted`,
					// No fixed errorMessage: retain the backend's refusal text verbatim.
					operation: {
						action: 'DetachVolume',
						actionLabel: 'Detach disk',
						targetKind: 'volume',
						targetId: volumeId,
						targetLabel: label,
						pendingNote: 'The guest must not be using the volume while it is detached.'
					}
				}
			);
			open = false;
		} catch (err) {
			formError = err instanceof Error && err.message ? err.message : 'Detach failed';
		} finally {
			submitting = false;
		}
	}
</script>

<Modal
	bind:open
	title="Detach disk"
	description={`Detach "${label}" from ${vmLabel}.`}
	closeDisabled={submitting}
>
	<div class="detach-body">
		<p class="warning" role="alert" data-testid="detach-disk-warning">
			The guest must not be using this volume before you detach it. Detaching a volume that is
			still in use can cause data loss or guest I/O errors.
		</p>
		<p class="detail">
			Volume: <strong>{label}</strong> (<code>{volumeId}</code>)
		</p>
		{#if formError}
			<div class="form-error" role="alert" data-testid="detach-disk-error">{formError}</div>
		{/if}
	</div>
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
			variant="danger"
			size="sm"
			loading={submitting}
			disabled={submitting}
			onclick={handleDetach}
		>
			Detach
		</Button>
	{/snippet}
</Modal>

<style>
	.detach-body {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.warning {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--status-warning-border);
		border-radius: 0.3rem;
		background: var(--status-warning-bg);
		color: var(--status-warning-text);
		font-size: var(--chv-text-sm);
	}

	.detail {
		margin: 0;
		font-size: var(--chv-text-sm);
		color: var(--shell-text);
	}

	.form-error {
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--color-danger);
		border-radius: 0.3rem;
		background: var(--color-danger-light);
		color: var(--color-danger);
		font-size: var(--chv-text-sm);
		margin: 0;
	}
</style>

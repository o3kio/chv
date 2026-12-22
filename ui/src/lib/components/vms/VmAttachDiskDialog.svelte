<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import FormField from '#lib/components/shared/FormField.svelte';
	import Select from '#lib/components/primitives/Select.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { listVolumes, mutateVolume } from '#lib/bff/volumes.ts';
	import type { VolumeListItem } from '#lib/bff/types.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import {
		buildAttachVolumePayload,
		filterUnattachedVolumesForNode
	} from '#lib/webui/vm-disks.ts';

	interface Props {
		open: boolean;
		vmId: string;
		vmName?: string;
		nodeId: string;
	}

	let { open = $bindable(false), vmId, vmName = '', nodeId }: Props = $props();

	const ids = $props.id();
	let volumes = $state<VolumeListItem[]>([]);
	let selectedId = $state('');
	let loading = $state(false);
	let submitting = $state(false);
	let loadError = $state('');
	let formError = $state('');

	const nodeUnavailable = $derived(nodeId.trim() === '');
	const vmLabel = $derived(vmName.trim() || vmId);
	const options = $derived(
		volumes.map((volume) => ({
			value: volume.volume_id,
			label: `${volume.name || volume.volume_id} (${volume.volume_id}) — ${volume.size || 'size not observed'}`
		}))
	);

	$effect(() => {
		if (open) {
			void loadVolumes();
		} else {
			selectedId = '';
			formError = '';
			loadError = '';
		}
	});

	function errorText(err: unknown, fallback: string): string {
		return err instanceof Error && err.message ? err.message : fallback;
	}

	async function loadVolumes() {
		selectedId = '';
		formError = '';
		loadError = '';
		if (nodeUnavailable) {
			volumes = [];
			return;
		}
		loading = true;
		try {
			const token = getStoredToken() ?? undefined;
			const response = await listVolumes({ page: 1, page_size: 200, filters: {} }, token);
			volumes = filterUnattachedVolumesForNode(response.items ?? [], nodeId);
		} catch (err) {
			volumes = [];
			loadError = errorText(err, 'Failed to load volumes');
		} finally {
			loading = false;
		}
	}

	async function handleAttach() {
		if (submitting) return;
		formError = '';
		const selected = volumes.find((volume) => volume.volume_id === selectedId);
		if (!selected) {
			formError = 'Select an unattached volume on the instance host.';
			return;
		}
		submitting = true;
		const token = getStoredToken() ?? undefined;
		const label = selected.name || selected.volume_id;
		try {
			await mutateWithRefresh(
				() => mutateVolume(buildAttachVolumePayload(selected.volume_id, vmId), token),
				{
					patterns: ['volumes:', 'vms:'],
					detailId: vmId,
					successMessage: `Attach volume ${label} accepted`,
					operation: {
						action: 'AttachVolume',
						actionLabel: 'Attach existing disk',
						targetKind: 'volume',
						targetId: selected.volume_id,
						targetLabel: label,
						pendingNote: 'The disk appears under Disks once the attach task completes.'
					}
				}
			);
			open = false;
		} catch (err) {
			formError = errorText(err, 'Attach failed');
		} finally {
			submitting = false;
		}
	}
</script>

<Modal
	bind:open
	title="Attach existing disk"
	description={`Choose an unattached volume on host ${nodeId || 'unknown'} to attach to ${vmLabel}.`}
	closeDisabled={submitting}
>
	<div class="attach-body">
		{#if nodeUnavailable}
			<div class="form-error" role="alert" data-testid="attach-disk-error">
				Instance host placement is unavailable; volumes cannot be matched to this instance.
			</div>
		{:else if loading}
			<p class="hint">Loading unattached volumes...</p>
		{:else if loadError}
			<div class="form-error" role="alert" data-testid="attach-disk-error">{loadError}</div>
		{:else if options.length === 0}
			<p class="hint">No unattached volumes are available on host {nodeId}.</p>
		{:else}
			<FormField label="Volume" required labelFor={`${ids}-volume`}>
				<Select
					id={`${ids}-volume`}
					bind:value={selectedId}
					options={options}
					placeholder="Select an unattached volume..."
					disabled={submitting}
				/>
			</FormField>
		{/if}
		{#if formError}
			<div class="form-error" role="alert" data-testid="attach-disk-error">{formError}</div>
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
			variant="primary"
			size="sm"
			loading={submitting}
			disabled={!selectedId || loading || submitting}
			onclick={handleAttach}
		>
			Attach
		</Button>
	{/snippet}
</Modal>

<style>
	.attach-body {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.hint {
		margin: 0;
		font-size: var(--chv-text-sm);
		color: var(--shell-text-muted);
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

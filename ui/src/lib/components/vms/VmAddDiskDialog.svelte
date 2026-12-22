<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import {
		createVolume,
		deleteVolume,
		getVolume,
		mutateVolume
	} from '#lib/bff/volumes.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { buildDeleteVolumePayload } from '#lib/webui/volume-delete.ts';
	import type { VolumeCreateFieldErrors } from '#lib/webui/volume-create.ts';
	import {
		buildAttachVolumePayload,
		formatAttachFailureMessage,
		suggestDiskName,
		validateAddDiskInput
	} from '#lib/webui/vm-disks.ts';
	import { untrack } from 'svelte';
	import VmAddDiskForm from './VmAddDiskForm.svelte';
	import VmAddDiskRecovery from './VmAddDiskRecovery.svelte';

	interface Props {
		open: boolean;
		vmId: string;
		vmName?: string;
		nodeId: string;
	}

	let { open = $bindable(false), vmId, vmName = '', nodeId }: Props = $props();

	const ids = $props.id();
	let name = $state('');
	let sizeGib = $state(10);
	let storageClass = $state('');
	let errors = $state<VolumeCreateFieldErrors>({});
	let formError = $state('');
	let submitting = $state(false);
	let recovery = $state<{ volumeId: string; name: string; message: string } | null>(null);
	let recoveryError = $state('');
	let attaching = $state(false);
	let deleting = $state(false);

	const vmLabel = $derived(vmName.trim() || vmId);
	const nodeUnavailable = $derived(nodeId.trim() === '');

	$effect(() => {
		if (open) {
			untrack(() => {
				name = suggestDiskName(vmName, vmId);
				sizeGib = 10;
				storageClass = '';
				errors = {};
				formError = '';
				submitting = false;
				recovery = null;
				recoveryError = '';
				attaching = false;
				deleting = false;
			});
		}
	});

	function errorText(err: unknown, fallback: string): string {
		return err instanceof Error && err.message ? err.message : fallback;
	}

	async function handleSubmit(event?: Event) {
		event?.preventDefault();
		if (submitting || recovery) return;
		formError = '';
		const validation = validateAddDiskInput({ name, nodeId, sizeGib, storageClass });
		errors = validation.errors;
		if (!validation.ok) return;

		const token = getStoredToken() ?? undefined;
		const payload = validation.payload;
		submitting = true;
		let createdId = '';
		try {
			const created = await mutateWithRefresh(() => createVolume(payload, token), {
				patterns: ['volumes:', 'vms:'],
				detailId: vmId,
				successMessage: `Create disk ${payload.name} accepted`,
				operation: {
					action: 'CreateVolume',
					actionLabel: 'Create disk',
					targetKind: 'volume',
					targetLabel: payload.name,
					pendingNote: 'The disk is created standalone, then attached as a second tracked operation.'
				}
			});
			createdId = created?.volume_id ?? '';
			if (!createdId) {
				formError =
					'The volume was accepted, but the response did not include a volume ID. Attach it from the Volumes page.';
				return;
			}
		} catch (err) {
			formError = errorText(err, 'Failed to create volume');
			return;
		}

		try {
			await mutateWithRefresh(
				() => mutateVolume(buildAttachVolumePayload(createdId, vmId), token),
				{
					patterns: ['volumes:', 'vms:'],
					detailId: vmId,
					successMessage: `Attach disk ${payload.name} accepted`,
					operation: {
						action: 'AttachVolume',
						actionLabel: 'Attach disk',
						targetKind: 'volume',
						targetId: createdId,
						targetLabel: payload.name,
						pendingNote: 'The disk appears under Disks once the attach task completes.'
					}
				}
			);
			open = false;
		} catch (err) {
			recovery = {
				volumeId: createdId,
				name: payload.name,
				message: formatAttachFailureMessage(
					payload.name,
					createdId,
					errorText(err, 'Attach failed')
				)
			};
		} finally {
			submitting = false;
		}
	}

	async function handleRetryAttach() {
		if (!recovery || attaching || deleting) return;
		const current = recovery;
		attaching = true;
		recoveryError = '';
		const token = getStoredToken() ?? undefined;
		try {
			await mutateWithRefresh(
				() => mutateVolume(buildAttachVolumePayload(current.volumeId, vmId), token),
				{
					patterns: ['volumes:', 'vms:'],
					detailId: vmId,
					successMessage: `Attach disk ${current.name} accepted`,
					operation: {
						action: 'AttachVolume',
						actionLabel: 'Retry attach disk',
						targetKind: 'volume',
						targetId: current.volumeId,
						targetLabel: current.name,
						pendingNote: 'The disk appears under Disks once the attach task completes.'
					}
				}
			);
			open = false;
		} catch (err) {
			recoveryError = errorText(err, 'Attach failed');
		} finally {
			attaching = false;
		}
	}

	async function handleDeleteCreated() {
		if (!recovery || attaching || deleting) return;
		deleting = true;
		recoveryError = '';
		const token = getStoredToken() ?? undefined;
		const volumeId = recovery.volumeId;
		const volumeName = recovery.name;
		try {
			const detail = await getVolume({ volume_id: volumeId }, token);
			const generation = detail.summary.desired_generation;
			await mutateWithRefresh(
				() => deleteVolume(buildDeleteVolumePayload(volumeId, generation), token),
				{
					patterns: ['volumes:', 'vms:'],
					detailId: vmId,
					successMessage: `Delete volume ${volumeName} accepted`,
					operation: {
						action: 'DeleteVolume',
						actionLabel: 'Delete created disk',
						targetKind: 'volume',
						targetId: volumeId,
						targetLabel: volumeName,
						pendingNote: 'Deleting the unattached volume removes its backing store on the node.'
					}
				}
			);
			open = false;
		} catch (err) {
			recoveryError = errorText(err, 'Delete volume failed');
		} finally {
			deleting = false;
		}
	}
</script>

<Modal
	bind:open
	title="Add disk"
	description={`Create a volume on ${nodeId || 'the instance host'} and attach it to ${vmLabel}.`}
	closeDisabled={submitting || attaching || deleting}
>
	{#if recovery}
		<VmAddDiskRecovery message={recovery.message} error={recoveryError} />
	{:else}
		<VmAddDiskForm
			idPrefix={ids}
			bind:name
			bind:sizeGib
			bind:storageClass
			{errors}
			{nodeId}
			{nodeUnavailable}
			{submitting}
			{formError}
			onSubmit={handleSubmit}
		/>
	{/if}
	{#snippet footer()}
		{#if recovery}
			<Button
				type="button"
				variant="secondary"
				size="sm"
				disabled={attaching || deleting}
				onclick={() => (open = false)}
			>
				Close
			</Button>
			<Button
				type="button"
				variant="danger"
				size="sm"
				loading={deleting}
				disabled={attaching || deleting}
				onclick={handleDeleteCreated}
			>
				Delete volume
			</Button>
			<Button
				type="button"
				variant="primary"
				size="sm"
				loading={attaching}
				disabled={attaching || deleting}
				onclick={handleRetryAttach}
			>
				Attach
			</Button>
		{:else}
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
				disabled={nodeUnavailable || submitting}
				onclick={() => void handleSubmit()}
			>
				Add disk
			</Button>
		{/if}
	{/snippet}
</Modal>

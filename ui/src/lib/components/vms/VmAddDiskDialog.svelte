<script lang="ts">
	import Modal from '#lib/components/primitives/Modal.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { createVolume, deleteVolume, getVolume, mutateVolume } from '#lib/bff/volumes.ts';
	import {
		isMutationOutcomeError,
		mutateWithRefresh,
		type MutationOutcomeError
	} from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import { buildDeleteVolumePayload } from '#lib/webui/volume-delete.ts';
	import { emptyDiskQosForm, type DiskQosFormValues } from '#lib/webui/disk-qos.ts';
	import type { VolumeCreateFieldErrors } from '#lib/webui/volume-create.ts';
	import {
		diskMutationErrorText as errorText,
		addDiskFooterMode,
		attachDiskOperation,
		attachDiskRecovery,
		buildAttachVolumePayload,
		createDiskOperation,
		CREATE_MISSING_VOLUME_ID_MESSAGE,
		deleteCreatedDiskOperation,
		formatAttachFailureMessage,
		resolveAddDiskRecovery,
		suggestDiskName,
		validateAddDiskInput,
		type AddDiskRecovery
	} from '#lib/webui/vm-disks.ts';
	import { untrack } from 'svelte';
	import VmAddDiskBlocked from './VmAddDiskBlocked.svelte';
	import VmAddDiskFooter from './VmAddDiskFooter.svelte';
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
	let qosValues = $state<DiskQosFormValues>(emptyDiskQosForm());
	let errors = $state<VolumeCreateFieldErrors>({});
	let formError = $state('');
	let submitting = $state(false);
	let recovery = $state<AddDiskRecovery | null>(null);
	let recoveryError = $state('');
	let attaching = $state(false);
	let deleting = $state(false);
	let outcomeKey = $state<string | null>(null);
	let outcomeOperationId = $state<string | null>(null);
	let outcomeLocked = $state(false);
	let outcomeMessage = $state('');

	const vmLabel = $derived(vmName.trim() || vmId);
	const nodeUnavailable = $derived(nodeId.trim() === '');
	const outcome = $derived(
		outcomeOperationId
			? operationOutcomes.byOperationId(outcomeOperationId)
			: operationOutcomes.byKey(outcomeKey)
	);
	const recoveryView = $derived(
		recovery ? resolveAddDiskRecovery(recovery, outcome?.phase) : null
	);
	const footerMode = $derived(
		addDiskFooterMode(recoveryView?.mode ?? null, Boolean(outcome), outcomeLocked)
	);

	$effect(() => {
		if (open) {
			untrack(() => {
				name = suggestDiskName(vmName, vmId);
				sizeGib = 10;
				storageClass = '';
				qosValues = emptyDiskQosForm();
				errors = {};
				formError = '';
				submitting = false;
				recovery = null;
				recoveryError = '';
				attaching = false;
				deleting = false;
				clearOutcome();
			});
		}
	});

	function clearOutcome() {
		outcomeKey = null;
		outcomeOperationId = null;
		outcomeLocked = false;
		outcomeMessage = '';
	}

	function recordNonRejectedOutcome(err: unknown): MutationOutcomeError | null {
		if (!isMutationOutcomeError(err) || err.outcomePhase === 'rejected') return null;
		outcomeKey = err.outcomeKey ?? null;
		outcomeOperationId = err.operationId ?? null;
		outcomeLocked = true;
		outcomeMessage = err.message;
		return err;
	}

	async function handleSubmit(event?: Event) {
		event?.preventDefault();
		if (submitting || recovery || outcomeLocked) return;
		formError = '';
		const validation = validateAddDiskInput({ name, nodeId, sizeGib, storageClass, qos: qosValues });
		errors = validation.errors;
		if (!validation.ok) return;

		const token = getStoredToken() ?? undefined;
		const payload = validation.payload;
		submitting = true;
		clearOutcome();
		try {
			let createdId = '';
			try {
				const created = await mutateWithRefresh(() => createVolume(payload, token), {
					patterns: ['volumes:', 'vms:'],
					detailId: vmId,
					successMessage: `Create disk ${payload.name} accepted`,
					throwOnRefreshFailure: true,
					operation: createDiskOperation(payload.name)
				});
				createdId = created?.volume_id ?? '';
				if (!createdId) {
					outcomeLocked = true;
					const taskId = created?.task_id?.trim();
					outcomeMessage = taskId
						? `${CREATE_MISSING_VOLUME_ID_MESSAGE} (task ${taskId})`
						: CREATE_MISSING_VOLUME_ID_MESSAGE;
					return;
				}
			} catch (err) {
				if (!recordNonRejectedOutcome(err)) {
					formError = errorText(err, 'Failed to create volume');
				}
				return;
			}

			try {
				await mutateWithRefresh(
					() => mutateVolume(buildAttachVolumePayload(createdId, vmId), token),
					{
						patterns: ['volumes:', 'vms:'],
						detailId: vmId,
						successMessage: `Attach disk ${payload.name} accepted`,
						throwOnRefreshFailure: true,
						operation: attachDiskOperation(createdId, payload.name)
					}
				);
				open = false;
			} catch (err) {
				const outcomeErr = recordNonRejectedOutcome(err);
				recovery = outcomeErr
					? attachDiskRecovery(createdId, payload.name, outcomeErr.outcomePhase)
					: {
							volumeId: createdId,
							name: payload.name,
							mode: 'failed',
							message: formatAttachFailureMessage(
								payload.name,
								createdId,
								errorText(err, 'Attach failed')
							)
						};
			}
		} finally {
			submitting = false;
		}
	}

	async function handleRetryAttach() {
		if (!recoveryView || recoveryView.mode !== 'failed' || attaching || deleting) return;
		const current = recoveryView;
		recovery = current;
		attaching = true;
		recoveryError = '';
		clearOutcome();
		const token = getStoredToken() ?? undefined;
		try {
			await mutateWithRefresh(
				() => mutateVolume(buildAttachVolumePayload(current.volumeId, vmId), token),
				{
					patterns: ['volumes:', 'vms:'],
					detailId: vmId,
					successMessage: `Attach disk ${current.name} accepted`,
					throwOnRefreshFailure: true,
					operation: attachDiskOperation(current.volumeId, current.name, 'Retry attach disk')
				}
			);
			open = false;
		} catch (err) {
			const outcomeErr = recordNonRejectedOutcome(err);
			if (outcomeErr) {
				recovery = attachDiskRecovery(current.volumeId, current.name, outcomeErr.outcomePhase);
			} else {
				recoveryError = errorText(err, 'Attach failed');
			}
		} finally {
			attaching = false;
		}
	}

	async function handleDeleteCreated() {
		if (!recovery || !recoveryView || recoveryView.mode === 'success' || attaching || deleting)
			return;
		const current = recoveryView;
		recovery = current;
		deleting = true;
		recoveryError = '';
		clearOutcome();
		const token = getStoredToken() ?? undefined;
		const { volumeId, name: volumeName } = current;
		try {
			const detail = await getVolume({ volume_id: volumeId }, token);
			await mutateWithRefresh(
				() =>
					deleteVolume(
						buildDeleteVolumePayload(volumeId, detail.summary.desired_generation),
						token
					),
				{
					patterns: ['volumes:', 'vms:'],
					detailId: vmId,
					successMessage: `Delete volume ${volumeName} accepted`,
					throwOnRefreshFailure: true,
					operation: deleteCreatedDiskOperation(volumeId, volumeName)
				}
			);
			open = false;
		} catch (err) {
			if (recordNonRejectedOutcome(err)) {
				recovery = null;
			} else {
				recoveryError = errorText(err, 'Delete volume failed');
			}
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
	{#if recoveryView}
		<VmAddDiskRecovery
			message={recoveryView.message}
			error={recoveryError}
			mode={recoveryView.mode}
			{outcome}
			target={vmLabel}
		/>
	{:else if outcome}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={vmLabel} />
	{:else if outcomeLocked}
		<VmAddDiskBlocked
			message={outcomeMessage || 'The create outcome is unknown — reconcile before retrying.'}
		/>
	{:else}
		<VmAddDiskForm
			idPrefix={ids}
			bind:name
			bind:sizeGib
			bind:storageClass
			bind:qosValues
			{errors}
			{nodeId}
			{nodeUnavailable}
			{submitting}
			{formError}
			onSubmit={handleSubmit}
		/>
	{/if}
	{#snippet footer()}
		<VmAddDiskFooter
			mode={footerMode}
			{submitting}
			{attaching}
			{deleting}
			{nodeUnavailable}
			onClose={() => (open = false)}
			onSubmit={() => void handleSubmit()}
			onRetryAttach={handleRetryAttach}
			onDeleteVolume={handleDeleteCreated}
		/>
	{/snippet}
</Modal>

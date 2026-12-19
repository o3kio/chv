<script lang="ts">
	import { tick, untrack } from 'svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import ConfirmDialog from '#lib/components/shared/ConfirmDialog.svelte';
	import { CreateVmWizardController } from '#lib/webui/create-vm-wizard.svelte.ts';
	import VmStep1Form from './VmStep1Form.svelte';
	import VmStep2Form from './VmStep2Form.svelte';
	import VmReviewPanel from './VmReviewPanel.svelte';
	import CreateVMModalFooter from './CreateVMModalFooter.svelte';
	import CreateVMWizardHeader from './CreateVMWizardHeader.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';

	interface Props {
		open?: boolean;
		onSuccess?: () => void;
	}

	let { open = $bindable(false), onSuccess }: Props = $props();

	const wizard = new CreateVmWizardController();

	$effect(() => {
		if (!open) {
			untrack(() => wizard.reset());
		} else {
			untrack(() => wizard.loadAll());
		}
	});

	function handleCancel() {
		if (wizard.attemptClose()) open = false;
	}

	async function discardAndClose() {
		wizard.confirmDiscard();
		// Let the nested confirmation trap unregister and return focus to the
		// wizard before the wizard itself closes and restores the trigger.
		await tick();
		open = false;
	}

	async function handleSubmit() {
		const completed = await wizard.submit();
		if (completed) {
			open = false;
			onSuccess?.();
		}
	}
</script>

<Modal
	bind:open
	closeOnBackdrop={!wizard.submitting}
	closeDisabled={wizard.submitting}
	beforeClose={() => wizard.attemptClose()}
	width="wide"
	initialFocus={wizard.step === 1
		? '#vm-name'
		: wizard.step === 2
			? '#vm-username'
			: '[role="dialog"]'}
>
	{#snippet header({ titleId })}
		<CreateVMWizardHeader {titleId} step={wizard.step} />
	{/snippet}

	{#if wizard.formError}
		<div
			class="rounded-sm border border-danger/30 bg-danger/10 px-3 py-2 text-sm text-danger mb-4"
			role="alert"
		>
			{wizard.formError}
		</div>
	{/if}

	{#if wizard.outcome}
		<OperationOutcomeNotice entry={wizard.outcome} fallbackTarget={wizard.outcomeTarget} />
	{:else if wizard.step === 1}
		<VmStep1Form
			bind:name={wizard.name}
			bind:imageId={wizard.imageId}
			bind:networkId={wizard.networkId}
			bind:placementTarget={wizard.placementTarget}
			bind:vcpu={wizard.vcpu}
			bind:memoryMb={wizard.memoryMb}
			bind:volumeSizeGb={wizard.volumeSizeGb}
			bind:storageClass={wizard.storageClass}
			bind:advancedOpen={wizard.advancedOpen}
			bind:hvOverrides={wizard.hvOverrides}
			bind:vsockEnabled={wizard.vsockEnabled}
			errors={wizard.displayStep1Errors}
			imageState={wizard.imageState}
			networkState={wizard.networkState}
			nodeState={wizard.nodeState}
			hypervisorState={wizard.hypervisorState}
			imageSelection={wizard.imageSelection}
			imageDetails={wizard.imageDetails}
			networkInfo={wizard.networkInfo}
			placementAssessment={wizard.placementAssessment}
			storageClasses={wizard.storageClasses}
			hasNfsNotice={wizard.hasNfsNotice}
			matchingPreset={wizard.matchingPreset}
			submitting={wizard.submitting}
			onNameBlur={() => wizard.validateName()}
			onSelectPreset={(preset) => wizard.applyPreset(preset)}
			onRetryImages={() => void wizard.loadImages()}
			onRetryNetworks={() => void wizard.loadNetworks()}
			onRetryNodes={() => void wizard.loadNodes()}
			onRetryHypervisor={() => void wizard.loadHypervisorSettings()}
		/>
	{:else if wizard.step === 2}
		<VmStep2Form
			bind:username={wizard.username}
			bind:sshKey={wizard.sshKey}
			bind:userData={wizard.userData}
			errors={wizard.guestErrors}
			submitting={wizard.submitting}
		/>
	{:else}
		<VmReviewPanel review={wizard.review} />
	{/if}

	{#snippet footer()}
		<CreateVMModalFooter
			step={wizard.step}
			submitting={wizard.submitting}
			done={Boolean(wizard.outcome)}
			canProceed={wizard.step === 1 ? wizard.canProceedToStep2 : wizard.canProceedToReview}
			onCancel={handleCancel}
			onNext={() => wizard.goNext()}
			onBack={() => wizard.back()}
			onSubmit={handleSubmit}
		/>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={wizard.confirmCloseOpen}
	title="Discard unsaved instance input?"
	description="You have entered configuration that has not been submitted. Closing now discards it and clears SSH keys and cloud-init content from memory."
	confirmText="Discard input"
	cancelText="Keep editing"
	variant="danger"
	onConfirm={() => void discardAndClose()}
	onCancel={() => wizard.confirmDiscard()}
/>

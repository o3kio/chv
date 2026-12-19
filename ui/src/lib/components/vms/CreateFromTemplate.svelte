<script lang="ts">
	import { tick } from 'svelte';
	import Modal from '#lib/components/primitives/Modal.svelte';
	import ConfirmDialog from '#lib/components/shared/ConfirmDialog.svelte';
	import FormField from '#lib/components/shared/FormField.svelte';
	import Input from '#lib/components/primitives/TextInput.svelte';
	import { createAPIClient, getStoredToken } from '#lib/api/client.ts';
	import { mutateWithRefresh, isMutationOutcomeError } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import { normalizeMutationResponse } from '#lib/webui/operation-outcome.ts';
	import { createVmOperationContext } from '#lib/webui/vm-operation-context.ts';
	import { validateCloudInitYaml, validateVmName } from '#lib/webui/vm-provisioning.ts';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import TemplateCloudInitSection from './TemplateCloudInitSection.svelte';
	import type { VMTemplate, Image, Network } from '#lib/api/types.ts';

	interface Props {
		open?: boolean;
		template?: VMTemplate | null;
		images?: Image[];
		networks?: Network[];
		onSuccess?: () => void;
	}

	let {
		open = $bindable(false),
		template = null,
		images = [],
		networks = [],
		onSuccess
	}: Props = $props();

	const client = createAPIClient({ token: getStoredToken() ?? undefined });

	let name = $state('');
	let cloudInitTemplateId = $state('');
	let cloudInitVars = $state<Record<string, string>>({});
	let customUserData = $state('');
	let useCustomUserData = $state(false);
	let submitting = $state(false);
	let formError = $state('');
	let nameError = $state('');
	let confirmCloseOpen = $state(false);
	let outcomeOperationId = $state<string | null>(null);
	let outcomeKey = $state<string | null>(null);
	let outcomeTarget = $state('');

	const outcome = $derived(
		outcomeOperationId
			? operationOutcomes.byOperationId(outcomeOperationId)
			: operationOutcomes.byKey(outcomeKey)
	);
	const customUserDataError = $derived(
		useCustomUserData ? validateCloudInitYaml(customUserData) : undefined
	);
	const isDirty = $derived(
		name.trim() !== '' ||
			cloudInitTemplateId !== '' ||
			Object.values(cloudInitVars).some((value) => value.trim() !== '') ||
			useCustomUserData ||
			(customUserData.trim() !== '' &&
				customUserData.trim() !== (template?.cloud_init_config ?? '').trim())
	);
	const templateImage = $derived(images.find((image) => image.id === template?.image_id));
	const templateNetwork = $derived(networks.find((network) => network.id === template?.network_id));
	const missingImage = $derived(
		Boolean(template?.image_id) &&
			template?.image_id !== 'default' &&
			images.length > 0 &&
			!templateImage
	);
	const missingNetwork = $derived(
		Boolean(template?.network_id) &&
			template?.network_id !== 'default' &&
			networks.length > 0 &&
			!templateNetwork
	);

	function resetForm() {
		name = '';
		cloudInitTemplateId = '';
		cloudInitVars = {};
		customUserData = '';
		useCustomUserData = false;
		submitting = false;
		formError = '';
		nameError = '';
		confirmCloseOpen = false;
		outcomeOperationId = null;
		outcomeKey = null;
		outcomeTarget = '';
	}

	function validateName(): boolean {
		nameError = validateVmName(name);
		return nameError === '';
	}

	function attemptClose(): boolean {
		if (outcome || !isDirty) return true;
		confirmCloseOpen = true;
		return false;
	}

	function handleCancel() {
		if (attemptClose()) open = false;
	}

	async function discardAndClose() {
		confirmCloseOpen = false;
		await tick();
		open = false;
	}

	async function handleSubmit() {
		if (!validateName()) return;
		if (!template) {
			formError = 'No template selected';
			return;
		}
		if (customUserDataError) {
			formError = 'Fix the highlighted cloud-init configuration before creating the instance.';
			return;
		}
		submitting = true;
		formError = '';
		outcomeOperationId = null;
		outcomeKey = null;
		const operation = createVmOperationContext(name);
		outcomeTarget = name.trim();
		try {
			const result = await mutateWithRefresh(
				() =>
					client.cloneFromTemplate(template.id, {
						name: name.trim(),
						variables: useCustomUserData ? {} : cloudInitVars,
						custom_user_data: useCustomUserData ? customUserData : undefined
					}),
				{
					patterns: ['vms:'],
					successMessage: 'Instance created',
					errorMessage: 'Could not create instance',
					operation
				}
			);
			const normalized = normalizeMutationResponse(result, operation);
			if (normalized.disposition === 'operation' && normalized.operation) {
				outcomeOperationId = normalized.operation.operationId;
				return;
			}
			if (normalized.disposition === 'synchronous') {
				open = false;
				onSuccess?.();
				resetForm();
			}
		} catch (err) {
			if (isMutationOutcomeError(err)) {
				if (err.outcomePhase === 'rejected') {
					formError = err.message;
					outcomeKey = null;
					outcomeOperationId = null;
				} else {
					outcomeKey = err.outcomeKey ?? null;
					outcomeOperationId = err.operationId ?? null;
					if (!outcomeKey && !outcomeOperationId) formError = err.message;
				}
			} else {
				formError = err instanceof Error && err.message ? err.message : 'Could not create instance';
			}
		} finally {
			submitting = false;
		}
	}

	$effect(() => {
		if (!open) resetForm();
	});

	$effect(() => {
		if (template && open && !useCustomUserData && customUserData.trim() === '' && template.cloud_init_config) {
			customUserData = template.cloud_init_config;
		}
	});
</script>

<Modal
	bind:open
	title="Create instance from template"
	closeOnBackdrop={!submitting}
	closeDisabled={submitting}
	beforeClose={() => attemptClose()}
	width="wide"
>
	{#if outcome}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={outcomeTarget} />
	{:else if template}
		<div class="space-y-5">
			<div class="bg-chrome rounded-lg p-4">
				<h3 class="text-sm font-semibold text-ink mb-2">Template: {template.name}</h3>
				<div class="grid grid-cols-2 gap-2 text-sm">
					<div class="text-muted">Resources:</div>
					<div class="text-ink">{template.vcpu} vCPU, {template.memory_mb} MB</div>
					<div class="text-muted">Image:</div>
					<div class="text-ink">
						{templateImage?.name || template.image_id || 'default'}
						{#if missingImage}
							<span class="block text-xs text-warning">
								Referenced image is not in the current inventory.
								<a class="underline" href="/images" target="_blank" rel="noopener">Open Images</a>
							</span>
						{/if}
					</div>
					<div class="text-muted">Network:</div>
					<div class="text-ink">
						{templateNetwork?.name || template.network_id || 'default'}
						{#if missingNetwork}
							<span class="block text-xs text-warning">
								Referenced network is not in the current inventory.
								<a class="underline" href="/networks" target="_blank" rel="noopener">Open Networks</a>
							</span>
						{/if}
					</div>
				</div>
			</div>
			{#if formError}
				<div class="rounded-sm border border-danger/30 bg-danger/10 px-3 py-2 text-sm text-danger" role="alert">
					{formError}
				</div>
			{/if}

			<FormField label="Instance name" error={nameError} required labelFor="vm-name">
				<Input
					id="vm-name"
					bind:value={name}
					placeholder="my-instance"
					disabled={submitting}
					onblur={validateName}
					data-focus-initial
				/>
			</FormField>

			<TemplateCloudInitSection
				bind:cloudInitTemplateId
				bind:cloudInitVars
				bind:customUserData
				bind:useCustomUserData
				{customUserDataError}
				{submitting}
			/>
		</div>
	{:else}
		<div class="text-center py-8 text-muted">No template selected</div>
	{/if}

	{#snippet footer()}
		<button
			type="button"
			onclick={handleCancel}
			disabled={submitting}
			class="px-4 py-2 rounded-sm border border-line text-ink bg-(--content-surface) hover:bg-chrome transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
		>
			{outcome ? 'Close' : 'Cancel'}
		</button>
		{#if !outcome}
			<button
				type="button"
				onclick={handleSubmit}
				disabled={submitting || !name.trim() || Boolean(customUserDataError)}
				class="px-4 py-2 rounded-sm bg-(--action-primary-bg) text-(--action-primary-text) font-medium hover:bg-(--action-primary-bg-hover) transition-colors disabled:bg-(--content-disabled-bg) disabled:text-(--content-disabled-text) disabled:cursor-not-allowed flex items-center gap-2"
			>
				{#if submitting}
					<svg class="animate-spin h-4 w-4" xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" aria-hidden="true">
						<circle class="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" stroke-width="4"></circle>
						<path class="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z"></path>
					</svg>
				{/if}
				{submitting ? 'Creating…' : 'Create instance'}
			</button>
		{/if}
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={confirmCloseOpen}
	title="Discard unsaved instance input?"
	description="You have entered configuration that has not been submitted. Closing now discards it and clears cloud-init values from memory."
	confirmText="Discard input"
	cancelText="Keep editing"
	variant="danger"
	onConfirm={() => void discardAndClose()}
	onCancel={() => (confirmCloseOpen = false)}
/>

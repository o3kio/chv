<script lang="ts">
	import FormField from '#lib/components/shared/FormField.svelte';
	import Input from '#lib/components/primitives/TextInput.svelte';
	import Select from '#lib/components/primitives/Select.svelte';
	import DiskQosFields from '#lib/components/shared/DiskQosFields.svelte';
	import type { DiskQosFormValues } from '#lib/webui/disk-qos.ts';
	import { STORAGE_CLASSES, type VolumeCreateFieldErrors } from '#lib/webui/volume-create.ts';

	interface Props {
		idPrefix: string;
		name: string;
		sizeGib: number;
		storageClass: string;
		qosValues: DiskQosFormValues;
		errors: VolumeCreateFieldErrors;
		nodeId: string;
		nodeUnavailable: boolean;
		submitting: boolean;
		formError: string;
		onSubmit: (event: Event) => void;
	}

	let {
		idPrefix,
		name = $bindable(''),
		sizeGib = $bindable(10),
		storageClass = $bindable(''),
		qosValues = $bindable(),
		errors,
		nodeId,
		nodeUnavailable,
		submitting,
		formError,
		onSubmit
	}: Props = $props();

	const storageClassOptions = [
		{ value: '', label: 'Node default (local)' },
		...STORAGE_CLASSES.map((item) => ({ value: item, label: item }))
	];
</script>

<form class="disk-form" onsubmit={onSubmit}>
	<FormField label="Name" error={errors.name} required labelFor={`${idPrefix}-name`}>
		<Input
			id={`${idPrefix}-name`}
			bind:value={name}
			placeholder="data-disk"
			disabled={submitting}
		/>
	</FormField>
	<FormField
		label="Placement node"
		error={nodeUnavailable ? 'Instance host placement is unavailable.' : errors.nodeId}
		required
		helper="Derived from the instance's host; disks are created on that node."
		labelFor={`${idPrefix}-node`}
	>
		<Input id={`${idPrefix}-node`} value={nodeId} readonly disabled={submitting} />
	</FormField>
	<FormField
		label="Size (GiB)"
		error={errors.size}
		required
		helper="Between 1 and 65536 GiB (64 TiB)"
		labelFor={`${idPrefix}-size`}
	>
		<Input
			id={`${idPrefix}-size`}
			type="number"
			min={1}
			max={65536}
			bind:value={sizeGib}
			disabled={submitting}
		/>
	</FormField>
	<FormField
		label="Storage class"
		error={errors.storageClass}
		helper="Defaults to the node's local backend when left blank."
		labelFor={`${idPrefix}-class`}
	>
		<Select
			id={`${idPrefix}-class`}
			bind:value={storageClass}
			options={storageClassOptions}
			disabled={submitting}
		/>
	</FormField>
	<DiskQosFields {idPrefix} bind:values={qosValues} {errors} disabled={submitting} />
	{#if formError}
		<div class="form-error" role="alert" data-testid="add-disk-error">{formError}</div>
	{/if}
</form>

<style>
	.disk-form {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.form-error {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--color-danger);
		border-radius: 0.3rem;
		background: var(--color-danger-light);
		color: var(--color-danger);
		font-size: var(--chv-text-sm);
	}
</style>

<script lang="ts">
	import FormField from '#lib/components/shared/FormField.svelte';
	import Input from '#lib/components/primitives/TextInput.svelte';
	import {
		DISK_QOS_BACKEND_NOTE,
		DISK_QOS_LIVE_CHANGE_NOTE,
		type DiskQosFormErrors,
		type DiskQosFormValues
	} from '#lib/webui/disk-qos.ts';

	interface Props {
		idPrefix: string;
		values: DiskQosFormValues;
		errors?: DiskQosFormErrors;
		disabled?: boolean;
	}

	let { idPrefix, values = $bindable(), errors = {}, disabled = false }: Props = $props();
</script>

<div class="disk-qos" data-testid="disk-qos-fields">
	<FormField
		label="Max bandwidth (bytes/s)"
		error={errors.maxBytesPerSec}
		helper="Optional sustained bandwidth cap; leave blank for no bandwidth limit."
		labelFor={`${idPrefix}-qos-bytes`}
	>
		<Input
			id={`${idPrefix}-qos-bytes`}
			type="text"
			inputmode="numeric"
			bind:value={values.maxBytesPerSec}
			placeholder="e.g. 104857600"
			{disabled}
		/>
	</FormField>
	<FormField label="Max IOPS" error={errors.maxIops} labelFor={`${idPrefix}-qos-iops`}>
		<Input
			id={`${idPrefix}-qos-iops`}
			type="text"
			inputmode="numeric"
			bind:value={values.maxIops}
			placeholder="e.g. 5000"
			{disabled}
		/>
	</FormField>
	<FormField
		label="Bandwidth burst (bytes)"
		error={errors.maxBytesBurst}
		helper="Optional one-time allowance; requires max bandwidth."
		labelFor={`${idPrefix}-qos-bytes-burst`}
	>
		<Input
			id={`${idPrefix}-qos-bytes-burst`}
			type="text"
			inputmode="numeric"
			bind:value={values.maxBytesBurst}
			placeholder="optional"
			{disabled}
		/>
	</FormField>
	<FormField
		label="IOPS burst"
		error={errors.maxIopsBurst}
		helper="Optional one-time allowance; requires max IOPS."
		labelFor={`${idPrefix}-qos-iops-burst`}
	>
		<Input
			id={`${idPrefix}-qos-iops-burst`}
			type="text"
			inputmode="numeric"
			bind:value={values.maxIopsBurst}
			placeholder="optional"
			{disabled}
		/>
	</FormField>
	<p class="qos-note" data-testid="disk-qos-note">{DISK_QOS_BACKEND_NOTE} {DISK_QOS_LIVE_CHANGE_NOTE}</p>
</div>

<style>
	.disk-qos {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.qos-note {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		line-height: 1.45;
	}
</style>

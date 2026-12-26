<script lang="ts">
	import Modal from '#lib/components/primitives/Modal.svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import DiskQosFields from '#lib/components/shared/DiskQosFields.svelte';
	import type { DiskQos } from '#lib/bff/types.ts';
	import {
		buildDiskQosPayload,
		diskQosFormFrom,
		validateDiskQosForm,
		type DiskQosFormErrors,
		type DiskQosFormValues
	} from '#lib/webui/disk-qos.ts';

	interface Props {
		open?: boolean;
		volumeId: string;
		currentQos?: DiskQos | null;
		onSave: (qos: DiskQos | null) => void;
	}

	let { open = $bindable(false), volumeId, currentQos = null, onSave }: Props = $props();

	let values = $state<DiskQosFormValues>(diskQosFormFrom(null));
	let errors = $state<DiskQosFormErrors>({});

	$effect(() => {
		if (open) {
			values = diskQosFormFrom(currentQos);
			errors = {};
		}
	});

	function handleSave() {
		const nextErrors = validateDiskQosForm(values);
		errors = nextErrors;
		if (Object.keys(nextErrors).length > 0) return;
		let qos: DiskQos | null = null;
		try {
			qos = buildDiskQosPayload(values);
		} catch {
			return;
		}
		open = false;
		onSave(qos);
	}
</script>

<Modal bind:open title="Edit disk QoS" description={`Volume ${volumeId}`}>
	<form id="edit-volume-qos-form" onsubmit={(event) => { event.preventDefault(); handleSave(); }} class="qos-form">
		<p class="qos-help">
			Leave all fields blank to clear configured QoS. For an existing attached disk, replacing
			or clearing QoS takes effect only after detach/re-attach or VM recreation/new attachment;
			it does not change a live disk.
		</p>
		<DiskQosFields idPrefix="volume-qos" bind:values errors={errors} />
	</form>
	{#snippet footer()}
		<Button variant="secondary" size="sm" onclick={() => (open = false)}>Cancel</Button>
		<Button variant="primary" size="sm" onclick={handleSave}>Save QoS</Button>
	{/snippet}
</Modal>

<style>
	.qos-form {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.qos-help {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		line-height: 1.45;
	}
</style>

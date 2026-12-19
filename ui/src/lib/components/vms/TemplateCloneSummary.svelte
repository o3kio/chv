<script lang="ts">
	import type { VMTemplate, Image, Network } from '#lib/api/types.ts';
	import {
		templateReferenceState,
		type TemplateReferenceState
	} from '#lib/webui/template-clone.ts';
	import type { PrerequisiteStatus } from '#lib/webui/vm-provisioning.ts';
	import TemplateReferenceNotice from './TemplateReferenceNotice.svelte';

	interface Props {
		template: VMTemplate;
		images: Image[];
		networks: Network[];
		imagesStatus: PrerequisiteStatus;
		imagesError: string;
		networksStatus: PrerequisiteStatus;
		networksError: string;
		onRetryImages?: () => void;
		onRetryNetworks?: () => void;
	}

	let {
		template,
		images,
		networks,
		imagesStatus,
		imagesError,
		networksStatus,
		networksError,
		onRetryImages,
		onRetryNetworks
	}: Props = $props();

	const templateImage = $derived(images.find((image) => image.id === template.image_id));
	const templateNetwork = $derived(networks.find((network) => network.id === template.network_id));
	const imageReference = $derived<TemplateReferenceState>(
		templateReferenceState(template.image_id, images.map((image) => image.id), imagesStatus)
	);
	const networkReference = $derived<TemplateReferenceState>(
		templateReferenceState(template.network_id, networks.map((network) => network.id), networksStatus)
	);
</script>

<div class="bg-chrome rounded-lg p-4">
	<h3 class="text-sm font-semibold text-ink mb-2">Template: {template.name}</h3>
	<div class="grid grid-cols-2 gap-2 text-sm">
		<div class="text-muted">Resources:</div>
		<div class="text-ink">{template.vcpu} vCPU, {template.memory_mb} MB</div>
		<div class="text-muted">Image:</div>
		<div class="text-ink">
			{templateImage?.name || template.image_id || 'default'}
			<TemplateReferenceNotice
				kind="image"
				referenceId={template.image_id ?? ''}
				state={imageReference}
				error={imagesError}
				setupHref="/images"
				setupLabel="Open Images"
				onRetry={onRetryImages}
			/>
		</div>
		<div class="text-muted">Network:</div>
		<div class="text-ink">
			{templateNetwork?.name || template.network_id || 'default'}
			<TemplateReferenceNotice
				kind="network"
				referenceId={template.network_id ?? ''}
				state={networkReference}
				error={networksError}
				setupHref="/networks"
				setupLabel="Open Networks"
				onRetry={onRetryNetworks}
			/>
		</div>
	</div>
</div>

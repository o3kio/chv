<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import VolumeTechnicalDetails from './VolumeTechnicalDetails.svelte';
	import type { VolumeDetailModel } from '#lib/webui/volume-detail-model.ts';
	import { buildVolumeDetailView } from '#lib/webui/volume-detail-view.ts';
	import { Info } from 'lucide-svelte';

	interface Props {
		detail: VolumeDetailModel;
	}

	let { detail }: Props = $props();

	const view = $derived(
		buildVolumeDetailView(detail.summary, detail.configuration, detail.recent_tasks)
	);
</script>

<SectionCard title="Volume configuration" icon={Info}>
	<PropertyGrid properties={view.configProps} columns={2} />
</SectionCard>
<VolumeTechnicalDetails {detail} />

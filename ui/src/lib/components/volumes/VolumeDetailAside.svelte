<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import type { VolumeDetailModel } from '#lib/webui/volume-detail-model.ts';
	import {
		healthPresentation,
		readOnlyPresentation,
		valueOrNotAvailable
	} from '#lib/webui/detail-presentation.ts';
	import { AlertTriangle } from 'lucide-svelte';

	interface Props {
		detail: VolumeDetailModel;
	}

	let { detail }: Props = $props();

	const summary = $derived(detail.summary);
	const health = $derived(
		healthPresentation(
			summary.health,
			'No volume health signal was supplied; health is not inferred from attachment or lifecycle status.'
		)
	);
	const backendProps = $derived([
		{
			label: 'Volume kind',
			...valueOrNotAvailable(summary.volume_kind, 'Volume kind was not supplied by the control plane.')
		},
		{
			label: 'Storage class',
			...valueOrNotAvailable(
				summary.storage_class,
				'Storage class was not supplied by the control plane.'
			)
		},
		{
			label: 'Device',
			value: summary.device_name?.trim() || 'Not observed',
			...(summary.device_name?.trim()
				? {}
				: { subtext: 'No device assignment was reported for this volume.' })
		},
		{ label: 'Read only', ...readOnlyPresentation(summary.read_only) }
	]);
</script>

<aside class="detail-side-span support-area" aria-label="Volume details">
	<SectionCard title="Storage backend">
		<PropertyGrid columns={1} properties={backendProps} />
		<p class="empty-hint">
			Storage class selects the backend class for this volume. Volumes are not listed in a
			separate pool catalog.
		</p>
	</SectionCard>

	<SectionCard title="Health" icon={AlertTriangle}>
		<PropertyGrid
			columns={1}
			properties={[
				{
					label: 'Reported health',
					value: health.value,
					tone: health.rowTone,
					subtext:
						health.subtext ?? 'Health is only the supplied signal; never inferred from attachment.'
				}
			]}
		/>
	</SectionCard>
</aside>

<style>
	.support-area {
		display: flex;
		flex-direction: column;
		gap: 1rem;
		min-width: 0;
	}

	.empty-hint {
		color: var(--shell-text-muted);
		font-size: var(--chv-text-xs);
		line-height: 1.5;
		margin: 0.65rem 0 0;
	}
</style>

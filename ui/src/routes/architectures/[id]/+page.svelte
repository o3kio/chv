<script lang="ts">
	import ArchitectureDetailContent from '#lib/components/architectures/detail/ArchitectureDetailContent.svelte';
	import { ArchitectureDetailController } from '#lib/architectures/detail-controller.svelte.ts';
	import type { PageData } from './$types';

	let { data }: { data: PageData } = $props();

	const controller = new ArchitectureDetailController(() => data.detail);
</script>

<svelte:head>
	<title>
		{controller.current ? `${controller.heading} · Architecture` : 'Architecture · CellHV'}
	</title>
</svelte:head>

<ArchitectureDetailContent {controller} />

<script lang="ts">
	import { untrack } from 'svelte';
	import { ArchitectureDetailController } from '#lib/architectures/detail-controller.svelte.ts';
	import type { ArchitectureDetailModel } from '#lib/architectures/detail-model.ts';

	interface Props {
		detail: ArchitectureDetailModel;
		onReady: (controller: ArchitectureDetailController) => void;
	}

	let { detail, onReady }: Props = $props();

	const controller = new ArchitectureDetailController(() => detail);
	untrack(() => onReady(controller));
</script>

<div data-testid="controller-current">{controller.current?.id ?? 'none'}</div>

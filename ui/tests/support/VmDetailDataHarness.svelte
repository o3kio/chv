<script lang="ts">
	import { untrack } from 'svelte';
	import { VmDetailDataController } from '#lib/webui/vm-detail-data.svelte.ts';

	interface Props {
		detail: { vmId: string; tab: string };
		onReady: (controller: VmDetailDataController) => void;
	}

	let { detail, onReady }: Props = $props();

	const controller = new VmDetailDataController(
		() => detail.vmId,
		() => detail.tab
	);
	untrack(() => onReady(controller));
</script>

<div data-testid="snapshot-count">{controller.snapshots.length}</div>

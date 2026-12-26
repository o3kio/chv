<script lang="ts">
	import NmiInstanceDialog from './NmiInstanceDialog.svelte';
	import { injectNmiFromDetail } from '#lib/webui/vm-detail-actions.ts';

	interface Props {
		open?: boolean;
		vmId: string;
		vmName: string;
	}

	let { open = $bindable(false), vmId, vmName }: Props = $props();

	async function handleConfirm(): Promise<boolean> {
		const ok = await injectNmiFromDetail(vmId, vmName);
		if (ok) open = false;
		return ok;
	}
</script>

<NmiInstanceDialog
	bind:open
	instanceName={vmName}
	instanceId={vmId}
	onConfirm={handleConfirm}
	onCancel={() => (open = false)}
/>

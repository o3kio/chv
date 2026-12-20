<script lang="ts">
	import type { ListPageMeta } from '#lib/webui/list-query.ts';
	import type { VmBulkWorkbench } from '#lib/webui/vm-bulk-workbench.svelte.ts';
	import BulkInstanceActionBar from './BulkInstanceActionBar.svelte';
	import BulkInstanceActionDialog from './BulkInstanceActionDialog.svelte';
	import BulkVmResults from './BulkVmResults.svelte';

	interface Props {
		bulk: VmBulkWorkbench;
		page: ListPageMeta;
	}

	let { bulk, page }: Props = $props();
</script>

<div class="flex flex-col gap-2">
	{#if bulk.selectedIds.length > 0}
		<BulkInstanceActionBar
			selectedIds={bulk.selectedIds}
			selectedItems={bulk.selectedItems}
			{page}
			role={bulk.roleHint}
			roleResolved={bulk.roleResolved}
			submitting={bulk.isSubmitting}
			onAction={bulk.requestAction}
			onClearSelection={() => bulk.setSelection([])}
		/>
	{/if}
	{#if bulk.run && bulk.results.length > 0}
		<BulkVmResults
			run={bulk.run}
			results={bulk.results}
			isSubmitting={bulk.isSubmitting}
			hasQueued={bulk.hasQueued}
			retryableIds={bulk.retryableIds}
			onStopSubmissions={bulk.stopSubmissions}
			onRetryRejected={bulk.retryRejected}
			onDismiss={bulk.dismiss}
		/>
	{/if}
</div>
<BulkInstanceActionDialog
	open={bulk.dialogAction !== null}
	preflight={bulk.dialogPreflight}
	onConfirm={bulk.confirmAction}
	onCancel={bulk.cancelAction}
/>

<script lang="ts">
	import { untrack } from 'svelte';
	import type { InstanceActionCapabilities } from '#lib/api/types.ts';
	import type { VmListItem } from '#lib/bff/types.ts';
	import type { ListPageMeta } from '#lib/webui/list-query.ts';
	import InstancesBulkPanel from '#lib/components/vms/InstancesBulkPanel.svelte';
	import { createVmBulkWorkbench, type VmBulkWorkbench } from './vm-bulk-workbench.svelte.ts';

	interface Props {
		items: VmListItem[];
		page: ListPageMeta;
		urlSearch?: string;
		capabilities?: InstanceActionCapabilities;
		onReady: (bulk: VmBulkWorkbench) => void;
	}

	let { items, page, urlSearch = '', capabilities, onReady }: Props = $props();
	const bulk = createVmBulkWorkbench({
		items: () => items,
		page: () => page,
		urlSearch: () => urlSearch,
		capabilities: () => capabilities
	});
	untrack(() => onReady(bulk));
</script>

<div
	data-testid="bulk-workbench-state"
	data-selected={bulk.selectedIds.join(',')}
	data-capabilities={JSON.stringify(bulk.capabilities ?? null)}
	data-migrate-loading={bulk.migrateNodesLoading}
	data-migrate-error={bulk.migrateNodesError ?? ''}
	data-migrate-target={bulk.migrateTargetNodeId}
	data-migrate-options={bulk.migrateTargetOptions.map((option) => option.nodeId).join(',')}
	data-dialog={bulk.dialogAction ?? ''}
	data-snapshot-name={bulk.snapshotName}
	data-snapshot-error={bulk.snapshotNameError ?? ''}
	data-results={bulk.results.map((result) => `${result.vmId}:${result.phase}`).join(',')}
></div>
<InstancesBulkPanel {bulk} {page} />

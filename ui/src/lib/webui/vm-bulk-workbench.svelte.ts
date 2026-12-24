/**
 * Page-scoped selection + bounded bulk action orchestration for the Instances
 * inventory (#1129, #1211). Selection is explicit and visible-page scoped; it
 * is cleared on URL/filter/page changes and on session reset, and pruned to
 * the current page whenever the inventory refreshes. Migrate targets come
 * from the existing node BFF inventory (schedulable hosts only); snapshot uses
 * one shared explicit name per run.
 */
import { onDestroy, onMount } from 'svelte';
import { getStoredToken } from '#lib/api/client.ts';
import { listNodes } from '#lib/bff/nodes.ts';
import type { InstanceActionCapabilities } from '#lib/api/types.ts';
import type { NodeListItem, VmListItem } from '#lib/bff/types.ts';
import { registerSessionResetListener } from '#lib/stores/session-reset.ts';
import type { ListPageMeta } from '#lib/webui/list-query.ts';
import { readStoredRoleHint } from '#lib/webui/vm-detail-actions.ts';
import {
	bulkMigrateTargetOptions,
	normalizeBulkSnapshotName,
	preflightBulkVmAction,
	validateBulkSnapshotName,
	type BulkVmAction
} from './vm-bulk-actions.ts';
import { VmBulkController } from './vm-bulk-controller.svelte.ts';

interface CreateVmBulkWorkbenchOptions {
	items: () => VmListItem[];
	page: () => ListPageMeta;
	urlSearch: () => string;
	capabilities?: () => InstanceActionCapabilities | undefined;
}

export function createVmBulkWorkbench(options: CreateVmBulkWorkbenchOptions) {
	const controller = new VmBulkController();
	let selectedIds = $state<string[]>([]);
	let dialogAction = $state<BulkVmAction | null>(null);
	let snapshotName = $state('');
	let roleHint = $state<string | null>(null);
	let roleResolved = $state(false);
	let migrateNodes = $state<NodeListItem[]>([]);
	let migrateNodesLoading = $state(true);
	let migrateNodesError = $state<string | null>(null);
	let migrateTargetNodeId = $state('');
	let lastSearch: string | null = null;
	let unregisterSessionReset: (() => void) | null = null;
	let mounted = false;
	let nodeLoadGeneration = 0;

	const selectedItems = $derived(options.items().filter((item) => selectedIds.includes(item.vm_id)));
	const capabilities = $derived(options.capabilities?.());
	const context = $derived({ role: roleHint, roleResolved, capabilities });
	const migrateTargetOptions = $derived(bulkMigrateTargetOptions(migrateNodes));
	const migrateTargetUnavailableReason = $derived.by(() => {
		if (migrateNodesLoading) return 'Loading eligible target hosts';
		if (migrateNodesError) return 'Target hosts failed to load; migration is disabled';
		if (migrateTargetOptions.length === 0) return 'No eligible target host is available';
		if (!migrateTargetNodeId) return 'Select a target host to enable migration';
		return null;
	});
	const migrateTargetLabel = $derived(
		migrateTargetOptions.find((option) => option.nodeId === migrateTargetNodeId)?.label ??
			(migrateTargetNodeId || null)
	);
	const snapshotNameError = $derived(validateBulkSnapshotName(snapshotName));

	const startPreflight = $derived(preflightBulkVmAction('start', selectedItems, context));
	const shutdownPreflight = $derived(preflightBulkVmAction('shutdown', selectedItems, context));
	const deletePreflight = $derived(preflightBulkVmAction('delete', selectedItems, context));
	const migratePreflight = $derived(
		preflightBulkVmAction('migrate', selectedItems, {
			...context,
			migrateTargetNodeId,
			migrateTargetUnavailableReason
		})
	);
	const snapshotPreflight = $derived(preflightBulkVmAction('snapshot', selectedItems, context));

	function preflightFor(action: BulkVmAction | null) {
		switch (action) {
			case 'start':
				return startPreflight;
			case 'shutdown':
				return shutdownPreflight;
			case 'delete':
				return deletePreflight;
			case 'migrate':
				return migratePreflight;
			case 'snapshot':
				return snapshotPreflight;
			default:
				return null;
		}
	}

	const dialogPreflight = $derived(preflightFor(dialogAction));

	const retryPreflight = $derived.by(() => {
		const run = controller.run;
		if (!run) return null;
		const rejectedIds = new Set(
			controller.results
				.filter(
					(result) =>
						result.action === run.action && result.phase === 'rejected' && !result.operationId
				)
				.map((result) => result.vmId)
		);
		if (rejectedIds.size === 0) return null;
		const retryItems = options.items().filter((item) => rejectedIds.has(item.vm_id));
		if (run.action === 'migrate') {
			return preflightBulkVmAction(run.action, retryItems, {
				...context,
				migrateTargetNodeId: run.targetNodeId ?? null,
				migrateTargetUnavailableReason: null
			});
		}
		return preflightBulkVmAction(run.action, retryItems, context);
	});
	const retryableIds = $derived(retryPreflight?.eligible.map((item) => item.vmId) ?? []);

	$effect(() => {
		const search = options.urlSearch();
		if (lastSearch === null) {
			lastSearch = search;
			return;
		}
		if (search !== lastSearch) {
			lastSearch = search;
			selectedIds = [];
			dialogAction = null;
			snapshotName = '';
		}
	});

	$effect(() => {
		const visible = new Set(options.items().map((item) => item.vm_id));
		if (selectedIds.length === 0) return;
		const pruned = selectedIds.filter((id) => visible.has(id));
		if (pruned.length !== selectedIds.length) {
			selectedIds = pruned;
			if (pruned.length === 0) {
				dialogAction = null;
				snapshotName = '';
			}
		}
	});

	async function loadMigrateNodes(): Promise<void> {
		const generation = ++nodeLoadGeneration;
		migrateNodesLoading = true;
		migrateNodesError = null;
		try {
			const token = getStoredToken() ?? undefined;
			const res = await listNodes({ page: 1, page_size: 100, filters: {} }, token);
			if (!mounted || generation !== nodeLoadGeneration) return;
			migrateNodes = res.items;
			const nextOptions = bulkMigrateTargetOptions(res.items);
			if (
				migrateTargetNodeId &&
				!nextOptions.some((option) => option.nodeId === migrateTargetNodeId)
			) {
				migrateTargetNodeId = '';
			}
		} catch (err) {
			if (!mounted || generation !== nodeLoadGeneration) return;
			migrateNodes = [];
			migrateTargetNodeId = '';
			migrateNodesError =
				err instanceof Error && err.message ? err.message : 'Failed to load target hosts';
		} finally {
			if (mounted && generation === nodeLoadGeneration) migrateNodesLoading = false;
		}
	}

	onMount(() => {
		mounted = true;
		roleHint = readStoredRoleHint();
		roleResolved = true;
		void loadMigrateNodes();
		unregisterSessionReset = registerSessionResetListener(() => {
			selectedIds = [];
			dialogAction = null;
			snapshotName = '';
			migrateTargetNodeId = '';
			controller.resetSession();
		});
	});

	onDestroy(() => {
		mounted = false;
		nodeLoadGeneration += 1;
		unregisterSessionReset?.();
		controller.resetSession();
	});

	function setSelection(ids: string[]): void {
		selectedIds = Array.from(new Set(ids));
		if (dialogAction !== null) dialogAction = null;
		snapshotName = '';
	}

	function setMigrateTargetNodeId(nodeId: string): void {
		migrateTargetNodeId = nodeId;
		if (dialogAction === 'migrate') dialogAction = null;
	}

	function setSnapshotName(value: string): void {
		snapshotName = value;
	}

	function requestAction(action: BulkVmAction): void {
		if (controller.isSubmitting) return;
		const preflight = preflightFor(action);
		if (!preflight || preflight.eligible.length === 0) return;
		if (action === 'migrate' && (migrateTargetUnavailableReason || !migrateTargetNodeId)) return;
		if (action === 'snapshot') snapshotName = '';
		dialogAction = action;
	}

	function cancelAction(): void {
		dialogAction = null;
		snapshotName = '';
	}

	function confirmAction(): void {
		const action = dialogAction;
		const preflight = preflightFor(action);
		if (!action || !preflight || controller.isSubmitting || preflight.eligible.length === 0) return;
		if (action === 'snapshot' && validateBulkSnapshotName(snapshotName)) return;
		if (action === 'migrate' && (migrateTargetUnavailableReason || !migrateTargetNodeId)) return;
		const started = controller.start(action, preflight, {
			targetNodeId: action === 'migrate' ? migrateTargetNodeId.trim() : undefined,
			snapshotName: action === 'snapshot' ? normalizeBulkSnapshotName(snapshotName) : undefined
		});
		if (!started) return;
		dialogAction = null;
		snapshotName = '';
	}

	function retryRejected(vmIds?: string[]): void {
		const run = controller.run;
		if (!run || controller.isSubmitting || !retryPreflight) return;
		const wanted = new Set(vmIds ?? retryableIds);
		const eligible = retryPreflight.eligible.filter((item) => wanted.has(item.vmId));
		if (eligible.length > 0) controller.retryRejected(eligible);
	}

	return {
		get selectedIds() {
			return selectedIds;
		},
		get selectedItems() {
			return selectedItems;
		},
		get capabilities() {
			return capabilities;
		},
		get roleHint() {
			return roleHint;
		},
		get roleResolved() {
			return roleResolved;
		},
		get dialogAction() {
			return dialogAction;
		},
		get dialogPreflight() {
			return dialogPreflight;
		},
		get startPreflight() {
			return startPreflight;
		},
		get shutdownPreflight() {
			return shutdownPreflight;
		},
		get deletePreflight() {
			return deletePreflight;
		},
		get migratePreflight() {
			return migratePreflight;
		},
		get snapshotPreflight() {
			return snapshotPreflight;
		},
		get snapshotName() {
			return snapshotName;
		},
		get snapshotNameError() {
			return snapshotNameError;
		},
		get migrateNodesLoading() {
			return migrateNodesLoading;
		},
		get migrateNodesError() {
			return migrateNodesError;
		},
		get migrateTargetNodeId() {
			return migrateTargetNodeId;
		},
		get migrateTargetOptions() {
			return migrateTargetOptions;
		},
		get migrateTargetLabel() {
			return migrateTargetLabel;
		},
		get migrateTargetUnavailableReason() {
			return migrateTargetUnavailableReason;
		},
		get results() {
			return controller.results;
		},
		get run() {
			return controller.run;
		},
		get isSubmitting() {
			return controller.isSubmitting;
		},
		get hasQueued() {
			return controller.hasQueued;
		},
		get retryableIds() {
			return retryableIds;
		},
		setSelection,
		setMigrateTargetNodeId,
		setSnapshotName,
		requestAction,
		cancelAction,
		confirmAction,
		retryRejected,
		stopSubmissions: () => {
			controller.stopSubmissions();
		},
		dismiss: () => {
			controller.dismiss();
		}
	};
}

export type VmBulkWorkbench = ReturnType<typeof createVmBulkWorkbench>;

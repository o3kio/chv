/**
 * Page-scoped selection + bounded bulk action orchestration for the Instances
 * inventory (#1129). Selection is explicit and visible-page scoped; it is
 * cleared on URL/filter/page changes and on session reset, and pruned to the
 * current page whenever the inventory refreshes.
 */
import { onDestroy, onMount } from 'svelte';
import type { VmListItem } from '#lib/bff/types.ts';
import { registerSessionResetListener } from '#lib/stores/session-reset.ts';
import type { ListPageMeta } from '#lib/webui/list-query.ts';
import { readStoredRoleHint } from '#lib/webui/vm-detail-actions.ts';
import {
	preflightBulkVmAction,
	type BulkVmAction
} from './vm-bulk-actions.ts';
import { VmBulkController } from './vm-bulk-controller.svelte.ts';

interface CreateVmBulkWorkbenchOptions {
	items: () => VmListItem[];
	page: () => ListPageMeta;
	urlSearch: () => string;
}

export function createVmBulkWorkbench(options: CreateVmBulkWorkbenchOptions) {
	const controller = new VmBulkController();
	let selectedIds = $state<string[]>([]);
	let dialogAction = $state<BulkVmAction | null>(null);
	let roleHint = $state<string | null>(null);
	let roleResolved = $state(false);
	let lastSearch: string | null = null;
	let unregisterSessionReset: (() => void) | null = null;

	const selectedItems = $derived(options.items().filter((item) => selectedIds.includes(item.vm_id)));
	const context = $derived({ role: roleHint, roleResolved });
	const startPreflight = $derived(preflightBulkVmAction('start', selectedItems, context));
	const shutdownPreflight = $derived(preflightBulkVmAction('shutdown', selectedItems, context));
	const dialogPreflight = $derived(
		dialogAction === 'start'
			? startPreflight
			: dialogAction === 'shutdown'
				? shutdownPreflight
				: null
	);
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
		return preflightBulkVmAction(
			run.action,
			options.items().filter((item) => rejectedIds.has(item.vm_id)),
			context
		);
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
		}
	});

	$effect(() => {
		const visible = new Set(options.items().map((item) => item.vm_id));
		if (selectedIds.length === 0) return;
		const pruned = selectedIds.filter((id) => visible.has(id));
		if (pruned.length !== selectedIds.length) {
			selectedIds = pruned;
			if (pruned.length === 0) dialogAction = null;
		}
	});

	onMount(() => {
		roleHint = readStoredRoleHint();
		roleResolved = true;
		unregisterSessionReset = registerSessionResetListener(() => {
			selectedIds = [];
			dialogAction = null;
			controller.resetSession();
		});
	});

	onDestroy(() => {
		unregisterSessionReset?.();
		controller.resetSession();
	});

	function setSelection(ids: string[]): void {
		selectedIds = Array.from(new Set(ids));
		if (dialogAction !== null) dialogAction = null;
	}

	function requestAction(action: BulkVmAction): void {
		if (controller.isSubmitting) return;
		const preflight = action === 'start' ? startPreflight : shutdownPreflight;
		if (preflight.eligible.length === 0) return;
		dialogAction = action;
	}

	function cancelAction(): void {
		dialogAction = null;
	}

	function confirmAction(): void {
		const action = dialogAction;
		const preflight =
			action === 'start' ? startPreflight : action === 'shutdown' ? shutdownPreflight : null;
		dialogAction = null;
		if (!action || !preflight || preflight.eligible.length === 0 || controller.isSubmitting) return;
		controller.start(action, preflight);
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

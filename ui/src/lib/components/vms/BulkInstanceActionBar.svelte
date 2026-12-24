<script lang="ts">
	import type { InstanceActionCapabilities } from '#lib/api/types.ts';
	import type { VmListItem } from '#lib/bff/types.ts';
	import type { ListPageMeta } from '#lib/webui/list-query.ts';
	import Button from '#lib/components/primitives/Button.svelte';
	import {
		bulkActionMeta,
		instanceCountLabel,
		preflightBulkVmAction,
		type BulkVmAction,
		type BulkVmMigrateTargetOption
	} from '#lib/webui/vm-bulk-actions.ts';

	interface Props {
		selectedIds: string[];
		selectedItems: VmListItem[];
		page: ListPageMeta;
		role: string | null;
		roleResolved: boolean;
		capabilities?: InstanceActionCapabilities;
		submitting?: boolean;
		migrateNodesLoading?: boolean;
		migrateNodesError?: string | null;
		migrateTargetNodeId?: string;
		migrateTargetOptions?: BulkVmMigrateTargetOption[];
		onMigrateTargetChange?: (nodeId: string) => void;
		onAction: (action: BulkVmAction) => void;
		onClearSelection: () => void;
	}

	let {
		selectedIds,
		selectedItems,
		page,
		role,
		roleResolved,
		capabilities,
		submitting = false,
		migrateNodesLoading = false,
		migrateNodesError = null,
		migrateTargetNodeId = '',
		migrateTargetOptions = [],
		onMigrateTargetChange = () => {},
		onAction,
		onClearSelection
	}: Props = $props();

	const actionOrder: readonly BulkVmAction[] = [
		'start',
		'shutdown',
		'migrate',
		'snapshot',
		'delete'
	];
	const context = $derived({ role, roleResolved, capabilities });
	const hasSelectedMigrateTarget = $derived(
		migrateTargetOptions.some((option) => option.nodeId === migrateTargetNodeId)
	);
	const migrateUnavailableReason = $derived.by(() => {
		if (migrateNodesLoading) return 'Loading eligible target hosts';
		if (migrateNodesError) return 'Target hosts failed to load; migration is disabled';
		if (migrateTargetOptions.length === 0) return 'No eligible target host is available';
		if (!hasSelectedMigrateTarget) return 'Select a target host to enable migration';
		return null;
	});
	const previews = $derived(
		actionOrder.map((action) => ({
			action,
			meta: bulkActionMeta(action),
			preflight: preflightBulkVmAction(
				action,
				selectedItems,
				action === 'migrate'
					? {
							...context,
							migrateTargetNodeId,
							migrateTargetUnavailableReason: migrateUnavailableReason
						}
					: context
			)
		}))
	);
	const scopeNote = $derived(
		`Page scope: page ${page.page} of ${page.totalPages} (${instanceCountLabel(page.totalItems)} matching in total). Only these ${instanceCountLabel(selectedIds.length)} explicitly selected on this page are targeted — not all matching instances and not other pages.`
	);

	function isActionDisabled(preview: (typeof previews)[number]): boolean {
		if (submitting || preview.preflight.eligible.length === 0) return true;
		if (preview.action === 'migrate') {
			return (
				migrateNodesLoading ||
				Boolean(migrateNodesError) ||
				migrateTargetOptions.length === 0 ||
				!hasSelectedMigrateTarget
			);
		}
		return false;
	}

	function handleMigrateTargetChange(event: Event): void {
		const target = event.currentTarget as HTMLSelectElement | null;
		onMigrateTargetChange(target?.value ?? '');
	}
</script>

{#if selectedIds.length > 0}
	<section
		class="rounded-[0.45rem] border border-(--shell-line) bg-(--shell-surface) p-3 text-(length:--chv-text-sm) text-(--shell-text-secondary)"
		aria-label="Bulk instance actions"
		data-testid="bulk-action-bar"
	>
		<div class="flex flex-wrap items-start justify-between gap-2">
			<div class="min-w-0">
				<h2 class="m-0 text-(length:--chv-text-sm) font-semibold text-(--shell-text)">
					Bulk instance actions
				</h2>
				<p
					class="m-0 mt-0.5 font-medium text-(--shell-text)"
					data-testid="bulk-selected-count"
					role="status"
					aria-live="polite"
				>
					{instanceCountLabel(selectedIds.length)} selected on this page
				</p>
			</div>
			<Button
				variant="ghost"
				size="sm"
				onclick={onClearSelection}
				ariaLabel={`Clear selection of ${instanceCountLabel(selectedIds.length)}`}
				data-testid="bulk-clear-selection"
			>
				Clear selection
			</Button>
		</div>

		<p class="m-0 mt-1.5 text-(length:--chv-text-xs) leading-relaxed" data-testid="bulk-scope-note">
			{scopeNote}
		</p>

		<div class="mt-2" data-testid="bulk-selected-ids">
			<span class="text-(length:--chv-text-xs) font-semibold uppercase tracking-wider text-(--shell-text-muted)">
				Selected instance IDs on this page
			</span>
			<ul class="m-0 mt-1 flex list-none flex-wrap gap-1.5 p-0">
				{#each selectedItems as item (item.vm_id)}
					<li
						class="inline-flex min-w-0 max-w-full flex-wrap items-center gap-1 rounded-full border border-(--shell-line) bg-(--shell-surface-muted) px-2 py-0.5 text-(length:--chv-text-xs)"
					>
						<span class="truncate font-medium text-(--shell-text)">{item.name}</span>
						<code class="break-all text-(--shell-text-muted)" data-testid="bulk-selected-id"
							>{item.vm_id}</code
						>
					</li>
				{/each}
			</ul>
		</div>

		<div class="mt-3 grid gap-2 sm:grid-cols-2">
			{#each previews as preview (preview.action)}
				<div
					class="flex min-w-0 flex-col gap-1.5 rounded-sm border border-(--shell-line) bg-(--shell-surface-muted) p-2.5"
					data-testid={`bulk-preflight-${preview.action}`}
					data-eligible={preview.preflight.eligible.length}
					data-skipped={preview.preflight.skipped.length}
				>
					<p class="m-0 font-semibold text-(--shell-text)">{preview.meta.actionLabel}</p>
					<p class="m-0 text-(length:--chv-text-xs)" data-testid={`bulk-preflight-count-${preview.action}`}>
						{preview.preflight.eligible.length} eligible · {preview.preflight.skipped.length} skipped
					</p>

					{#if preview.action === 'migrate'}
						<div class="flex flex-col gap-1" data-testid="bulk-migrate-controls">
							{#if migrateNodesLoading}
								<p class="m-0 text-(length:--chv-text-xs)" data-testid="bulk-migrate-nodes-loading">
									Loading eligible target hosts…
								</p>
							{:else if migrateNodesError}
								<p
									class="m-0 text-(length:--chv-text-xs) text-danger"
									role="alert"
									data-testid="bulk-migrate-nodes-error"
								>
									Target hosts failed to load: {migrateNodesError}. Migration is disabled.
								</p>
							{:else if migrateTargetOptions.length === 0}
								<p class="m-0 text-(length:--chv-text-xs)" data-testid="bulk-migrate-no-targets">
									No eligible target host is available. Migration is disabled.
								</p>
							{:else}
								<label
									for="bulk-migrate-target"
									class="text-(length:--chv-text-xs) font-medium text-(--shell-text)"
								>
									Target host
								</label>
								<select
									id="bulk-migrate-target"
									class="rounded-sm border border-(--shell-line) bg-(--shell-surface) px-2 py-1 text-(length:--chv-text-xs) text-(--shell-text)"
									value={migrateTargetNodeId}
									disabled={submitting}
									onchange={handleMigrateTargetChange}
									data-testid="bulk-migrate-target"
								>
									<option value="" disabled>Select target host…</option>
									{#each migrateTargetOptions as option (option.nodeId)}
										<option value={option.nodeId}>{option.label}</option>
									{/each}
								</select>
							{/if}
							<p class="m-0 text-(length:--chv-text-xs)" data-testid="bulk-migrate-note">
								Stop-the-world (pause-first) only; live migration is not available.
							</p>
						</div>
					{/if}

					{#if preview.action === 'snapshot'}
						<p class="m-0 text-(length:--chv-text-xs)" data-testid="bulk-snapshot-note">
							Uses one shared explicit snapshot name entered in the confirmation dialog. Not available
							until its task completes.
						</p>
					{/if}

					{#if preview.action === 'delete'}
						<p class="m-0 text-(length:--chv-text-xs)" data-testid="bulk-delete-note">
							Removes selected instances from inventory and detaches disks; volumes and their data are
							retained. Cannot be undone.
						</p>
					{/if}

					{#if preview.preflight.eligible.length > 0}
						<p
							class="m-0 break-words text-(length:--chv-text-xs)"
							data-testid={`bulk-eligible-${preview.action}`}
						>
							Will submit for:
							{preview.preflight.eligible.map((item) => `${item.name} (${item.vmId})`).join(', ')}
						</p>
					{/if}
					{#if preview.preflight.skipped.length > 0}
						<ul class="m-0 list-none space-y-1 p-0">
							{#each preview.preflight.skipped as item (item.vmId)}
								<li
									class="break-words text-(length:--chv-text-xs) text-(--shell-text-muted)"
									data-testid={`bulk-skipped-${preview.action}`}
								>
									{preview.meta.verb} skipped for {item.name} ({item.vmId}) — {item.reason}
								</li>
							{/each}
						</ul>
					{/if}
					<Button
						variant={preview.action === 'shutdown' || preview.action === 'delete' ? 'danger' : 'primary'}
						size="sm"
						disabled={isActionDisabled(preview)}
						ariaLabel={`${preview.meta.actionLabel} · ${selectedIds.length} selected — ${preview.preflight.eligible.length} of ${instanceCountLabel(selectedIds.length)} eligible`}
						onclick={() => onAction(preview.action)}
						data-testid={`bulk-${preview.action}-button`}
					>
						{preview.meta.actionLabel} · {selectedIds.length} selected
					</Button>
				</div>
			{/each}
		</div>
	</section>
{/if}

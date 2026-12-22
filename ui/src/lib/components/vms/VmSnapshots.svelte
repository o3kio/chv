<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import type { VmSnapshotItem } from '#lib/bff/types.ts';
	import { deleteSnapshot, restoreSnapshot } from '#lib/bff/snapshots.ts';
	import { getStoredToken } from '#lib/api/client.ts';
	import { mutateWithRefresh, isMutationOutcomeError } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import ConfirmAction from '#lib/components/shared/ConfirmAction.svelte';
	import { Camera } from 'lucide-svelte';
	import VmSnapshotsTable from './VmSnapshotsTable.svelte';
	import VmSnapshotCreateModal from './VmSnapshotCreateModal.svelte';
	import {
		MISSING_DESIRED_GENERATION_MESSAGE,
		buildRestoreSnapshotPayload
	} from '#lib/webui/snapshot-restore.ts';

	interface Props {
		vmId: string;
		desiredGeneration?: number;
		snapshots?: VmSnapshotItem[];
		loading?: boolean;
		error?: string | null;
		onRefreshSnapshots?: () => void | Promise<void>;
	}

	let {
		vmId,
		desiredGeneration,
		snapshots: propSnapshots = [],
		loading: propLoading = false,
		error: propError = null,
		onRefreshSnapshots
	}: Props = $props();

	let snapshots = $state<VmSnapshotItem[]>([]);
	let createOpen = $state(false);

	let restoreOpen = $state(false);
	let restoreTarget = $state<VmSnapshotItem | null>(null);
	let restoreSubmitting = $state(false);
	let restoreError = $state<string | null>(null);

	let deleteOpen = $state(false);
	let deleteTarget = $state<VmSnapshotItem | null>(null);
	let deleteSubmitting = $state(false);
	let outcomeKey = $state<string | null>(null);
	const outcome = $derived(operationOutcomes.byKey(outcomeKey));

	let loading = $derived(propLoading);
	let error = $derived(propError);

	$effect(() => {
		snapshots = propSnapshots;
	});

	async function handleRestore() {
		if (!restoreTarget) return;
		const target = restoreTarget;
		const payload = buildRestoreSnapshotPayload(vmId, target.snapshot_id, desiredGeneration);
		if (!payload) {
			restoreError = MISSING_DESIRED_GENERATION_MESSAGE;
			outcomeKey = null;
			return;
		}
		restoreError = null;
		restoreSubmitting = true;
		outcomeKey = null;
		try {
			const token = getStoredToken() ?? undefined;
			await mutateWithRefresh(
				() => restoreSnapshot(payload, token),
				{
					patterns: ['vms:'],
					throwOnRefreshFailure: true,
					errorMessage: 'Snapshot restore failed',
					onSuccess: () => onRefreshSnapshots?.(),
					operation: {
						action: 'RestoreSnapshot',
						actionLabel: 'Restore snapshot',
						targetKind: 'snapshot',
						targetId: target.snapshot_id,
						targetLabel: `${vmId}/${target.snapshot_id}`,
						pendingNote: 'The guest state is not restored until the task completes.',
						expectOperationReference: true
					}
				}
			);
			restoreOpen = false;
			restoreTarget = null;
		} catch (err) {
			if (isMutationOutcomeError(err) && err.outcomePhase !== 'rejected') {
				outcomeKey = err.outcomeKey ?? null;
			} else {
				restoreError =
					err instanceof Error && err.message ? err.message : 'Snapshot restore failed';
			}
		} finally {
			restoreSubmitting = false;
		}
	}

	async function handleDelete() {
		if (!deleteTarget) return;
		const target = deleteTarget;
		deleteSubmitting = true;
		outcomeKey = null;
		try {
			const token = getStoredToken() ?? undefined;
			await mutateWithRefresh(
				() => deleteSnapshot({ vm_id: vmId, snapshot_id: target.snapshot_id }, token),
				{
					patterns: ['vms:'],
					throwOnRefreshFailure: true,
					errorMessage: 'Snapshot deletion failed',
					allowMissingOperationReference: true,
					onSuccess: () => onRefreshSnapshots?.(),
					operation: {
						action: 'DeleteSnapshot',
						actionLabel: 'Delete snapshot',
						targetKind: 'snapshot',
						targetId: target.snapshot_id,
						targetLabel: `${vmId}/${target.snapshot_id}`
					}
				}
			);
			deleteOpen = false;
			deleteTarget = null;
		} catch (err) {
			if (isMutationOutcomeError(err) && err.outcomePhase !== 'rejected') {
				outcomeKey = err.outcomeKey ?? null;
			}
		} finally {
			deleteSubmitting = false;
		}
	}
</script>

<SectionCard title="Snapshots" icon={Camera} badgeLabel={String(snapshots.length)}>
	{#if outcome}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={vmId} />
	{/if}
	{#if restoreError}
		<div class="restore-error" role="alert" data-testid="snapshot-restore-error">
			{restoreError}
		</div>
	{/if}
	<div class="snapshot-header">
		<Button
			variant="primary"
			size="sm"
			onclick={() => {
				createOpen = true;
			}}
		>
			<Camera size={14} />
			Create Snapshot
		</Button>
	</div>

	<VmSnapshotsTable
		{snapshots}
		{loading}
		{error}
		onRestore={(snapshot) => {
			restoreError = null;
			restoreTarget = snapshot;
			restoreOpen = true;
		}}
		onDelete={(snapshot) => {
			deleteTarget = snapshot;
			deleteOpen = true;
		}}
	/>
</SectionCard>

<VmSnapshotCreateModal bind:open={createOpen} {vmId} onCreated={onRefreshSnapshots} />

<!-- Restore Confirm -->
<ConfirmAction
	bind:open={restoreOpen}
	title="Restore Snapshot"
	description="The instance must be stopped to restore a snapshot. Restoring replaces the instance's current disk state with the selected snapshot."
	actionType="restore"
	confirmText="Restore"
	onConfirm={handleRestore}
/>

<!-- Delete Confirm -->
<ConfirmAction
	bind:open={deleteOpen}
	title="Delete Snapshot"
	description="This snapshot will be permanently deleted. This action cannot be undone."
	actionType="delete"
	confirmText="Delete"
	onConfirm={handleDelete}
/>

<style>
	.snapshot-header {
		display: flex;
		justify-content: flex-end;
		margin-bottom: 0.75rem;
	}

	.restore-error {
		margin-bottom: 0.75rem;
		padding: 0.6rem 0.75rem;
		border: 1px solid var(--color-danger);
		border-radius: 0.3rem;
		background: var(--color-danger-light);
		color: var(--color-danger);
		font-size: var(--chv-text-sm);
	}
</style>

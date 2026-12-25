<script lang="ts">
	import type { VmSnapshotItem } from '#lib/bff/types.ts';
	import type { ShellTone } from '#lib/shell/app-shell.ts';
	import InventoryTable from '#lib/components/shell/InventoryTable.svelte';
	import EmptyInfrastructureState from '#lib/components/shell/EmptyInfrastructureState.svelte';
	import LoadingState from '#lib/components/shell/LoadingState.svelte';
	import ErrorState from '#lib/components/shell/ErrorState.svelte';
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import { RotateCcw, Trash2, LoaderCircle } from 'lucide-svelte';
	import { formatDateTimeLabel } from '#lib/webui/formatters.ts';

	interface Props {
		snapshots: VmSnapshotItem[];
		loading: boolean;
		error: string | null;
		onRestore: (snapshot: VmSnapshotItem) => void;
		onDelete: (snapshot: VmSnapshotItem) => void;
	}

	let { snapshots, loading, error, onRestore, onDelete }: Props = $props();

	const columns = [
		{ key: 'name', label: 'Name' },
		{ key: 'description', label: 'Description' },
		{ key: 'created_at', label: 'Created' },
		{ key: 'status', label: 'Status' },
		{ key: 'actions', label: 'Actions', align: 'right' as const }
	];

	const rows = $derived(
		snapshots.map((s) => ({
			...s,
			created_at: formatDateTimeLabel(new Date(s.created_at).getTime()),
			status: { label: s.status, tone: normalizeTone(s.status) }
		}))
	);

	function normalizeTone(status: string): ShellTone {
		const s = status.toLowerCase();
		if (['ready', 'completed', 'success'].includes(s)) return 'healthy';
		if (['creating', 'pending', 'restoring'].includes(s)) return 'warning';
		if (['failed', 'error'].includes(s)) return 'failed';
		return 'unknown';
	}
</script>

{#if loading && snapshots.length === 0}
	<LoadingState
		title="Loading snapshots..."
		description="Fetching snapshot inventory from control plane."
	/>
{:else if error && snapshots.length === 0}
	<ErrorState title="Failed to Load Snapshots" description={error} hint="Try refreshing the page." />
{:else if snapshots.length === 0}
	<EmptyInfrastructureState
		title="No Snapshots"
		description="This instance has no snapshots."
		hint="Create a snapshot to preserve the current instance state."
	/>
{:else}
	{#if loading}
		<div class="refresh-indicator">
			<span class="animate-spin"><LoaderCircle size={14} /></span>
			<span>Refreshing snapshots…</span>
		</div>
	{/if}
	<InventoryTable {columns} {rows}>
		{#snippet cell({ column, row })}
			{#if column.key === 'actions'}
				<div class="action-cell">
					<button
						type="button"
						class="btn-icon btn-icon-sm"
						aria-label="Restore snapshot"
						title="Restore snapshot"
						onclick={() => onRestore(row as unknown as VmSnapshotItem)}
					>
						<RotateCcw size={14} />
					</button>
					<button
						type="button"
						class="btn-icon btn-icon-danger btn-icon-sm"
						aria-label="Delete snapshot"
						title="Delete snapshot"
						onclick={() => onDelete(row as unknown as VmSnapshotItem)}
					>
						<Trash2 size={14} />
					</button>
				</div>
			{:else if column.key === 'name'}
				<span class="cell-name">{row.name}</span>
			{:else if column.key === 'description'}
				{@const description = typeof row.description === 'string' ? row.description.trim() : ''}
				{#if description}
					<span class="cell-description" title={description}>{description}</span>
				{:else}
					<span class="cell-empty" aria-label="No description">—</span>
				{/if}
			{:else if column.key === 'status'}
				<StatusBadge label={row.status.label} tone={row.status.tone} />
			{:else}
				<span class="cell-text">{(row as Record<string, unknown>)[column.key]}</span>
			{/if}
		{/snippet}
	</InventoryTable>
{/if}

<style>
	.action-cell {
		display: flex;
		justify-content: flex-end;
		gap: 0.35rem;
	}

	.btn-icon {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		width: 1.75rem;
		height: 1.75rem;
		border-radius: 0.3rem;
		border: 1px solid var(--content-control-border);
		background: var(--content-surface);
		color: var(--shell-text-secondary);
		cursor: pointer;
		transition: all 0.15s;
	}

	.btn-icon:hover {
		background: var(--shell-surface-muted);
		color: var(--shell-text);
	}

	.btn-icon-danger:hover {
		border-color: var(--color-danger);
		color: var(--color-danger);
		background: var(--color-danger-light);
	}

	.btn-icon-sm {
		width: 1.5rem;
		height: 1.5rem;
	}

	.cell-name {
		font-weight: 600;
		color: var(--shell-text);
	}

	.cell-text {
		color: var(--shell-text-secondary);
	}

	.cell-description {
		display: block;
		max-width: 18rem;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--shell-text-secondary);
	}

	.cell-empty {
		color: var(--shell-text-muted);
	}

	.refresh-indicator {
		display: flex;
		align-items: center;
		gap: 0.4rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		padding: 0.35rem 0.5rem;
		margin-bottom: 0.5rem;
		background: var(--shell-surface-muted);
		border-radius: 0.25rem;
		width: fit-content;
	}

	.animate-spin {
		animation: spin 1s linear infinite;
	}

	@keyframes spin {
		from {
			transform: rotate(0deg);
		}
		to {
			transform: rotate(360deg);
		}
	}
</style>

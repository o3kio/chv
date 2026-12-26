<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import ActionStrip from '#lib/components/shell/ActionStrip.svelte';
	import { buildDeleteConfirmText } from '#lib/webui/volume-delete.ts';
	import { Activity, Link2, Unlink, Maximize2, Trash2 } from 'lucide-svelte';

	interface Props {
		volumeName: string;
		volumeSize: string;
		attachedVmId: string;
		pendingAction: string | null;
		onAttach: () => void;
		onDetach: () => void;
		onResize: () => void;
		onEditQos: () => void;
		onDelete: () => void;
	}

	let {
		volumeName,
		volumeSize,
		attachedVmId,
		pendingAction,
		onAttach,
		onDetach,
		onResize,
		onEditQos,
		onDelete
	}: Props = $props();

	let confirmingAction = $state<string | null>(null);

	function handleActionClick(action: string, needsConfirm = false) {
		if (needsConfirm) {
			confirmingAction = action;
		} else if (action === 'attach') {
			onAttach();
		} else if (action === 'resize') {
			onResize();
		} else if (action === 'edit-qos') {
			onEditQos();
		}
	}
</script>

<div class="header-actions">
	<ActionStrip>
		{#if confirmingAction === 'delete'}
			<!-- #522 DP12: the delete confirm — the page's existing
			     Confirm/Cancel pattern, with copy naming the volume,
			     its size, and the irreversibility (the design's words). -->
			<div class="confirm-group">
				<span class="confirm-text">{buildDeleteConfirmText(volumeName, volumeSize)}</span>
				<Button
					variant="danger"
					size="sm"
					disabled={pendingAction !== null}
					onclick={() => {
						confirmingAction = null;
						onDelete();
					}}
				>
					Confirm
				</Button>
				<Button variant="secondary" size="sm" onclick={() => (confirmingAction = null)}>
					Cancel
				</Button>
			</div>
		{:else if confirmingAction}
			<div class="confirm-group">
				<span class="confirm-text">Confirm <strong>{confirmingAction}</strong>?</span>
				<Button
					variant="danger"
					size="sm"
					onclick={() => {
						confirmingAction = null;
						onDetach();
					}}
				>
					Confirm
				</Button>
				<Button variant="secondary" size="sm" onclick={() => (confirmingAction = null)}>
					Cancel
				</Button>
			</div>
		{:else}
			<Button
				variant="primary"
				size="sm"
				disabled={!!attachedVmId || pendingAction !== null}
				onclick={() => handleActionClick('attach')}
			>
				<Link2 size={14} />
				{pendingAction === 'attach' ? 'Attaching...' : 'Attach'}
			</Button>
			<Button
				variant="secondary"
				size="sm"
				disabled={!attachedVmId || pendingAction !== null}
				onclick={() => handleActionClick('detach', true)}
			>
				<Unlink size={14} />
				{pendingAction === 'detach' ? 'Detaching...' : 'Detach'}
			</Button>
			<Button
				variant="secondary"
				size="sm"
				disabled={pendingAction !== null}
				onclick={() => handleActionClick('resize')}
			>
				<Maximize2 size={14} />
				{pendingAction === 'resize' ? 'Resizing...' : 'Resize'}
			</Button>
			<Button
				variant="secondary"
				size="sm"
				disabled={pendingAction !== null}
				title="For an existing attached disk, changes take effect only after detach/re-attach or VM recreation/new attachment; never live"
				onclick={() => handleActionClick('edit-qos')}
			>
				<Activity size={14} />
				{pendingAction === 'update_qos' ? 'Updating QoS...' : 'Edit QoS'}
			</Button>
			<!-- #522 DP12: detail-page-only danger Delete. Disabled while
			     attached — the DP5 mirror made visible (the guard's 400 names
			     the detach path; the tooltip says the same before the round
			     trip). No list-row delete exists, by design. -->
			<Button
				variant="danger"
				size="sm"
				disabled={!!attachedVmId || pendingAction !== null}
				title={attachedVmId
					? 'Volume is attached — detach it before deleting'
					: pendingAction === 'delete'
						? 'Deleting'
						: 'Delete volume'}
				onclick={() => handleActionClick('delete', true)}
			>
				<Trash2 size={14} />
				{pendingAction === 'delete' ? 'Deleting...' : 'Delete'}
			</Button>
		{/if}
	</ActionStrip>
</div>

<style>
	.header-actions {
		display: flex;
		gap: 0.5rem;
	}

	.confirm-group {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: 0.5rem;
		background: var(--color-danger-light);
		padding: 0.25rem 0.5rem;
		border-radius: 0.25rem;
		border: 1px solid var(--color-danger);
	}

	.confirm-text {
		font-size: 0.875rem;
		color: var(--color-ink);
	}
</style>

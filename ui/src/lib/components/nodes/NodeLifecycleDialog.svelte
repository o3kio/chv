<script lang="ts">
	import Modal from '#lib/components/primitives/Modal.svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import { AlertTriangle } from 'lucide-svelte';
	import type { NodeLifecycleAction } from './node-lifecycle.ts';

	interface Props {
		open?: boolean;
		action: NodeLifecycleAction;
		nodeId: string;
		busy?: boolean;
		onConfirm: (opts: {
			allow_workload_stop: boolean;
			force: boolean;
			reason: string;
		}) => void;
		onCancel?: () => void;
	}

	let { open = $bindable(false), action, nodeId, busy = false, onConfirm, onCancel }: Props =
		$props();

	let allowWorkloadStop = $state(false);
	let force = $state(false);
	let reason = $state('');
	let typedNodeId = $state('');

	const title = $derived(
		action === 'remove'
			? `Remove ${nodeId}`
			: action === 'drain'
				? `Drain ${nodeId}`
				: `Enter maintenance on ${nodeId}`
	);

	const description = $derived(
		action === 'remove'
			? 'Removal tombstones the node identity and revokes its certificate. The node id can never be reused: re-enrollment needs a new node id.'
			: action === 'drain'
				? 'Drain stops new placement. Running workloads keep running unless you opt in to stopping them.'
				: 'Maintenance moves the node out of placement. Running workloads block the transition unless you force it with a reason.'
	);

	const reasonRequired = $derived(action === 'remove' || (action === 'enter_maintenance' && force));
	const canConfirm = $derived(
		!busy &&
			(!reasonRequired || reason.trim().length > 0) &&
			(action !== 'remove' || typedNodeId === nodeId)
	);

	function reset() {
		allowWorkloadStop = false;
		force = false;
		reason = '';
		typedNodeId = '';
	}

	function cancel() {
		reset();
		open = false;
		onCancel?.();
	}

	function confirm() {
		if (!canConfirm) return;
		onConfirm({
			allow_workload_stop: allowWorkloadStop,
			force,
			reason: reason.trim()
		});
		reset();
		open = false;
	}
</script>

<Modal bind:open {title} {description} onClose={cancel}>
	<div class="lifecycle-body">
		{#if action === 'remove'}
			<div class="danger-note">
				<AlertTriangle size={16} />
				<span>Destructive and irreversible. Requires an admin session.</span>
			</div>
			<label class="field">
				<span>Reason (required)</span>
				<input bind:value={reason} placeholder="e.g. hardware decommission" />
			</label>
			<label class="field">
				<span>Type <code>{nodeId}</code> to confirm</span>
				<input bind:value={typedNodeId} placeholder={nodeId} autocomplete="off" />
			</label>
			<label class="checkbox">
				<input type="checkbox" bind:checked={allowWorkloadStop} />
				<span>Stop workloads still running on this node</span>
			</label>
		{:else if action === 'drain'}
			<label class="checkbox">
				<input type="checkbox" bind:checked={allowWorkloadStop} />
				<span>Stop workloads still running on this node</span>
			</label>
			<label class="field">
				<span>Reason (optional)</span>
				<input bind:value={reason} placeholder="e.g. rack maintenance" />
			</label>
		{:else}
			<label class="checkbox">
				<input type="checkbox" bind:checked={force} />
				<span>Force maintenance with running workloads</span>
			</label>
			<label class="field">
				<span>Reason {force ? '(required when forcing)' : '(optional)'}</span>
				<input bind:value={reason} placeholder="e.g. kernel upgrade" />
			</label>
		{/if}
	</div>

	{#snippet footer()}
		<Button variant="secondary" onclick={cancel} disabled={busy}>Cancel</Button>
		<Button
			variant={action === 'remove' ? 'danger' : 'primary'}
			onclick={confirm}
			disabled={!canConfirm}
			loading={busy}
		>
			{action === 'remove' ? 'REMOVE_NODE' : action === 'drain' ? 'DRAIN' : 'ENTER_MAINTENANCE'}
		</Button>
	{/snippet}
</Modal>

<style>
	.lifecycle-body {
		display: flex;
		flex-direction: column;
		gap: 0.875rem;
	}

	.danger-note {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--chv-color-danger, #b91c1c);
		border-radius: 0.25rem;
		color: var(--chv-color-danger, #b91c1c);
		font-size: var(--chv-text-xs);
	}

	.field {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}

	.field input {
		height: 2.25rem;
		padding: 0 0.5rem;
		border: 1px solid var(--chv-color-neutral-300);
		border-radius: 0.25rem;
		background: var(--bg-surface);
		color: var(--shell-text);
		font-size: var(--chv-text-sm);
	}

	.checkbox {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		font-size: var(--chv-text-sm);
		color: var(--shell-text);
	}
</style>

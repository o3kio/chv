<script lang="ts">
	import Modal from '#lib/components/primitives/Modal.svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import { AlertTriangle } from 'lucide-svelte';
	import type { Snippet } from 'svelte';
	import type { NodeHostedVm } from '#lib/bff/types.ts';
	import type { NodeLifecycleAction } from './node-lifecycle.ts';

	interface Props {
		open?: boolean;
		action: NodeLifecycleAction;
		nodeId: string;
		nodeName?: string;
		workloads?: NodeHostedVm[];
		/** Whether the affected-instance list is loaded or still unavailable. */
		workloadsState?: 'ready' | 'loading' | 'unavailable';
		/** Mutation refusal/error text surfaced inside the open dialog. */
		error?: string;
		/** Optional outcome/reconcile notice rendered inside the open dialog. */
		notice?: Snippet;
		busy?: boolean;
		onConfirm: (opts: {
			allow_workload_stop: boolean;
			force: boolean;
			reason: string;
		}) => void | boolean | Promise<void | boolean>;
		onCancel?: () => void;
	}

	let {
		open = $bindable(false),
		action,
		nodeId,
		nodeName,
		workloads = [],
		workloadsState = 'ready',
		error = '',
		notice,
		busy = false,
		onConfirm,
		onCancel
	}: Props = $props();

	let allowWorkloadStop = $state(false);
	let force = $state(false);
	let reason = $state('');
	let typedNodeId = $state('');
	let submitting = $state(false);

	const hostLabel = $derived(nodeName ? `${nodeName} (${nodeId})` : nodeId);
	const title = $derived(
		action === 'remove'
			? `Remove host ${hostLabel}?`
			: action === 'drain'
				? `Drain host ${hostLabel}?`
				: `Enter maintenance on ${hostLabel}?`
	);
	const description = $derived(
		action === 'remove'
			? 'Removal takes this host out of service, tombstones the host identity, and revokes its certificate. It cannot be undone, and the host ID cannot be reused for re-enrollment.'
			: action === 'drain'
				? 'Drain pauses new placement on this host. On core-managed hosts, preflight-clean migratable instances still follow the re-home path; the stop opt-in only explicitly stops preflight-refused or Blocked instances (failed/rolled-back/cancelled outcomes are neither migrated nor stopped). On legacy hosts, the control plane refuses the request unless you opt in to stopping affected instances.'
				: 'Maintenance moves this host out of placement. If any affected instance may still run, the request is refused unless you force it with a reason. Forcing does not stop instances.'
	);
	const reasonRequired = $derived(action === 'remove' || (action === 'enter_maintenance' && force));
	const disabledReason = $derived(
		busy || submitting
			? 'Operation in progress; wait for it to finish.'
			: action === 'remove' && typedNodeId.trim() !== nodeId
				? `Type the host ID (${nodeId}) to confirm.`
				: reasonRequired && reason.trim().length === 0
					? 'Enter a reason to continue.'
					: null
	);
	const canConfirm = $derived(disabledReason === null);
	const confirmLabel = $derived(
		action === 'remove' ? 'Remove host' : action === 'drain' ? 'Drain host' : 'Enter maintenance'
	);

	function workloadLabel(workload: NodeHostedVm): string {
		const source = workload.power_state_source;
		const state =
			source && source !== 'observed' ? `${workload.power_state} (${source})` : workload.power_state;
		return `${workload.name} (${workload.vm_id}) — ${state}`;
	}

	function reset() {
		allowWorkloadStop = false;
		force = false;
		reason = '';
		typedNodeId = '';
	}

	function cancel() {
		if (busy || submitting) return;
		reset();
		open = false;
		onCancel?.();
	}

	async function confirm() {
		if (!canConfirm || submitting) return;
		submitting = true;
		try {
			const result = await onConfirm({
				allow_workload_stop: allowWorkloadStop,
				force,
				reason: reason.trim()
			});
			if (result === false) return;
			reset();
			open = false;
		} catch {
			// Keep the dialog and operator input open for retry.
		} finally {
			submitting = false;
		}
	}
</script>

<Modal bind:open {title} {description} closeDisabled={busy || submitting} onClose={cancel}>
	<div class="lifecycle-body">
		<section class="workloads" aria-label="Affected instances">
			<p class="workloads-title">
				{#if workloadsState === 'ready'}
					Affected instances ({workloads.length})
				{:else}
					Affected instances
				{/if}
			</p>
			{#if workloadsState === 'loading'}
				<p class="workloads-empty">Loading affected instances…</p>
			{:else if workloadsState === 'unavailable'}
				<p class="workloads-empty">Affected instances could not be loaded for this host.</p>
			{:else if workloads.length === 0}
				<p class="workloads-empty">No instances are currently recorded on this host.</p>
			{:else}
				<ul class="workloads-list">
					{#each workloads as workload (workload.vm_id)}
						<li>{workloadLabel(workload)}</li>
					{/each}
				</ul>
			{/if}
		</section>

		{#if action === 'remove'}
			<div class="danger-note">
				<AlertTriangle size={16} aria-hidden="true" />
				<div>
					<p class="danger-title">Destructive and irreversible. Requires an admin session, a reason, and the host ID.</p>
					<ul class="notes-list">
						<li>Unreachable hosts and hosts with in-flight operations are refused.</li>
						<li>
							If affected instances may still run and you opt in to stopping them, legacy hosts
							attempt a graceful stop and escalate to force-stop after the grace window; core-managed
							hosts wait for graceful stops and never force-stop.
						</li>
						<li>The host identity is tombstoned and its certificate revoked; the host ID cannot be reused.</li>
					</ul>
				</div>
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
				<span>Opt in to stopping affected instances before removal (required if any may still run)</span>
			</label>
		{:else if action === 'drain'}
			<label class="checkbox">
				<input type="checkbox" bind:checked={allowWorkloadStop} />
				<span>On core-managed hosts, stop opt-in explicitly stops only preflight-refused or Blocked instances; preflight-clean migratable instances still re-home (failed/rolled-back/cancelled outcomes are neither migrated nor stopped). On legacy hosts, opt-in stops affected instances (graceful stop; causes downtime).</span>
			</label>
			{#if workloads.length > 0 && !allowWorkloadStop}
				<p class="note" role="status">
					Without the stop opt-in, core-managed hosts keep preflight-refused or Blocked
					instances running and refuse the drain; preflight-clean migratable instances still
					follow the re-home path. Legacy hosts may block drain until you opt in to stopping
					affected instances. Volumes are not deleted.
				</p>
			{/if}
		{:else}
			<label class="checkbox">
				<input type="checkbox" bind:checked={force} />
				<span>Force maintenance while instances may still run (does not stop instances)</span>
			</label>
			{#if workloads.length > 0 && !force}
				<p class="note" role="status">
					Affected instances may block maintenance unless you force it with a reason.
				</p>
			{/if}
			<label class="field">
				<span>Reason {force ? '(required when forcing)' : '(optional)'}</span>
				<input bind:value={reason} placeholder="e.g. kernel upgrade" />
			</label>
		{/if}

		{@render notice?.()}
		{#if error}
			<p class="confirm-error" role="alert">{error}</p>
		{/if}
		{#if disabledReason}
			<p class="confirm-hint" role="status">{disabledReason}</p>
		{/if}
	</div>
	{#snippet footer()}
		<Button variant="secondary" onclick={cancel} disabled={busy || submitting}>Cancel</Button>
		<Button
			variant={action === 'remove' ? 'danger' : 'primary'}
			onclick={confirm}
			disabled={!canConfirm || busy || submitting}
			loading={busy || submitting}
		>
			{busy || submitting ? 'Working…' : confirmLabel}
		</Button>
	{/snippet}
</Modal>
<style>
	.lifecycle-body {
		display: flex;
		flex-direction: column;
		gap: 0.875rem;
	}
	.workloads {
		border: 1px solid var(--shell-line);
		border-radius: 0.25rem;
		background: var(--shell-surface-muted);
		padding: 0.625rem 0.75rem;
	}
	.workloads-title {
		margin: 0 0 0.25rem;
		font-size: var(--chv-text-xs);
		font-weight: 600;
		color: var(--shell-text-muted);
		text-transform: uppercase;
		letter-spacing: 0.05em;
	}
	.workloads-empty { margin: 0; font-size: var(--chv-text-sm); color: var(--shell-text-secondary); }
	.workloads-list { margin: 0; padding-left: 1.1rem; font-size: var(--chv-text-sm); color: var(--shell-text); }
	.danger-note {
		display: flex;
		align-items: flex-start;
		gap: 0.5rem;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--chv-color-danger, #b91c1c);
		border-radius: 0.25rem;
		color: var(--chv-color-danger, #b91c1c);
		font-size: var(--chv-text-xs);
	}
	.danger-note :global(svg) {
		flex-shrink: 0;
		margin-top: 1px;
	}
	.danger-title { margin: 0 0 0.25rem; font-weight: 600; }
	.notes-list { margin: 0; padding-left: 1.1rem; line-height: 1.45; }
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
		align-items: flex-start;
		gap: 0.5rem;
		font-size: var(--chv-text-sm);
		color: var(--shell-text);
	}
	.note,
	.confirm-hint {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}
	.confirm-error {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--chv-color-danger, #b91c1c);
		border-radius: 0.25rem;
		color: var(--chv-color-danger, #b91c1c);
		font-size: var(--chv-text-xs);
	}
	.confirm-hint { font-weight: 600; }
</style>

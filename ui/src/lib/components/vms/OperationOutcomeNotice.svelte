<script lang="ts">
	import { operationOutcomes, type OperationOutcomeEntry } from '#lib/stores/operation-outcome.svelte.ts';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import { getStoredToken } from '#lib/api/client.ts';
	import { operationRetryGuidance } from '#lib/webui/operation-outcome.ts';
	import { sanitizeDiagnosticText } from '#lib/webui/task-detail.ts';
	import { taskDetailHref } from '#lib/webui/tasks.ts';

	interface Props {
		entry: OperationOutcomeEntry;
		fallbackTarget?: string;
	}

	let { entry, fallbackTarget = '' }: Props = $props();
	let reconciling = $state(false);
	let refreshing = $state(false);
	let reconcileError = $state('');
	const entryIdentity = $derived(`${entry.key}:${entry.operationId ?? ''}:${entry.phase}`);
	const guidance = $derived(operationRetryGuidance(entry.phase));
	const entryRevision = $derived(`${entryIdentity}:${entry.updatedAt}`);

	// A local reconcile error belongs to the entry phase that produced it. Clear
	// it when an external terminal update (for example SSE) advances the entry.
	$effect(() => {
		if (entryRevision) reconcileError = '';
	});

	const targetPatterns: Record<string, string> = {
		vm: 'vms:',
		snapshot: 'vms:',
		node: 'nodes:',
		network: 'networks:',
		volume: 'volumes:',
		image: 'images:',
		template: 'templates:',
		vmtemplate: 'templates:'
	};

	const labels: Record<OperationOutcomeEntry['phase'], string> = {
		submitting: 'Submitting',
		'accepted-running': 'Accepted — pending',
		'terminal-success': 'Completed',
		'terminal-failure': 'Failed',
		'terminal-cancelled': 'Cancelled',
		'refresh-unknown': 'State refresh unknown',
		ambiguous: 'Outcome unknown',
		rejected: 'Rejected'
	};

	const tone = $derived(
		entry.phase === 'terminal-success'
			? 'success'
			: entry.phase === 'accepted-running' ||
				  entry.phase === 'submitting' ||
				  entry.phase === 'terminal-cancelled'
				? 'info'
				: 'danger'
	);
	const canReconcile = $derived(
		Boolean(entry.operationId) &&
			['accepted-running', 'refresh-unknown', 'ambiguous'].includes(entry.phase)
	);
	const taskQuery = $derived(entry.operationId ?? entry.targetId ?? entry.targetLabel ?? fallbackTarget);
	const taskHref = $derived(
		entry.operationId
			? taskDetailHref(entry.operationId)
			: taskQuery
				? `/tasks?query=${encodeURIComponent(taskQuery)}`
				: '/tasks'
	);
	const displayMessage = $derived(sanitizeDiagnosticText(entry.message) ?? entry.message);
	const displayErrorCode = $derived(sanitizeDiagnosticText(entry.errorCode));
	const displayErrorMessage = $derived(sanitizeDiagnosticText(entry.errorMessage));
	const displayRefreshError = $derived(sanitizeDiagnosticText(entry.refreshError));
	const displayReconcileError = $derived(sanitizeDiagnosticText(reconcileError));

	function isCurrentEntry(startedEpoch: number, startedKey: string): boolean {
		return (
			operationOutcomes.epoch === startedEpoch && entry.key === startedKey &&
			operationOutcomes.byKey(startedKey) !== undefined
		);
	}

	async function reconcile() {
		if (!entry.operationId || reconciling) return;
		const startedEpoch = operationOutcomes.epoch;
		const startedKey = entry.key;
		const startedIdentity = entryIdentity;
		const hadRefreshError = Boolean(entry.refreshError);
		reconciling = true;
		reconcileError = '';
		try {
			const updated = await operationOutcomes.reconcile(
				entry.operationId,
				getStoredToken() ?? undefined
			);
			if (!isCurrentEntry(startedEpoch, startedKey)) return;
			if (!updated) {
				if (entryIdentity === startedIdentity) {
					reconcileError = `Task ${entry.operationId} was not found; inspect task history before retrying.`;
				}
				return;
			}
			reconcileError = '';
			if (hadRefreshError) await refreshState();
		} catch (err) {
			if (!isCurrentEntry(startedEpoch, startedKey)) return;
			if (entryIdentity !== startedIdentity) return;
			const reason = err instanceof Error && err.message ? err.message : 'request failed';
			reconcileError = `Could not reconcile task ${entry.operationId}: ${reason}.`;
		} finally {
			reconciling = false;
		}
	}

	async function refreshState() {
		if (refreshing) return;
		const startedEpoch = operationOutcomes.epoch;
		const startedKey = entry.key;
		const startedIdentity = entryIdentity;
		refreshing = true;
		const failedScope = entry.refreshScope;
		const derivedPattern = entry.targetKind
			? targetPatterns[entry.targetKind.toLowerCase()]
			: undefined;
		const patterns = failedScope?.patterns ?? (derivedPattern ? [derivedPattern] : undefined);
		const sidebar = failedScope ? failedScope.sidebar === true : true;
		const detailId = failedScope?.detailId ?? entry.targetId;
		const refreshOpts = {
			...(patterns ? { patterns } : {}),
			sidebar,
			...(detailId ? { detailId } : {})
		};
		try {
			await liveState.invalidateAndRefresh(refreshOpts);
			if (!isCurrentEntry(startedEpoch, startedKey)) return;
			if (entryIdentity !== startedIdentity) return;
			operationOutcomes.recordRefreshSuccess(refreshOpts);
		} catch (err) {
			if (!isCurrentEntry(startedEpoch, startedKey)) return;
			if (entryIdentity !== startedIdentity) return;
			const reason = err instanceof Error && err.message ? err.message : 'refresh failed';
			operationOutcomes.recordRefreshUnknown(
				{
					action: entry.action,
					actionLabel: entry.actionLabel,
					targetKind: entry.targetKind,
					targetId: entry.targetId,
					targetLabel: entry.targetLabel
				},
				entry.operationId,
				reason,
				entry.key,
				undefined,
				refreshOpts
			);
		} finally {
			refreshing = false;
		}
	}
</script>

<div
	class="outcome-notice outcome-notice--{tone}"
	role={tone === 'danger' ? 'alert' : 'status'}
	aria-live={tone === 'danger' ? 'assertive' : 'polite'}
	data-testid="operation-outcome"
	data-phase={entry.phase}
>
	<div class="outcome-heading">
		<span class="outcome-label">{labels[entry.phase]}</span>
		{#if entry.operationId}
			<code class="outcome-id" data-testid="operation-reference">{entry.operationId}</code>
		{/if}
	</div>
	<p class="outcome-message">{displayMessage}</p>
	{#if entry.phase === 'terminal-success'}
		<p class="outcome-target">The operation completed successfully; no retry is needed.</p>
	{:else if guidance}
		<p class="outcome-target" data-testid="operation-guidance">{guidance}</p>
	{/if}
	{#if displayErrorCode || displayErrorMessage}
		<p class="outcome-cause">
			{#if displayErrorCode}<span data-testid="operation-error-code">{displayErrorCode}</span>{/if}
			{#if displayErrorMessage}<span data-testid="operation-error-message">{displayErrorMessage}</span>{/if}
		</p>
	{/if}
	{#if entry.targetLabel || entry.targetId}
		<p class="outcome-target">Target: {entry.targetLabel || entry.targetId}</p>
	{/if}
	{#if entry.retriedAfter}
		<p class="outcome-target" data-testid="operation-retried-after">
			Retried after task {entry.retriedAfter}
		</p>
	{/if}
	{#if displayRefreshError && entry.phase !== 'refresh-unknown'}
		<p class="outcome-target" data-testid="operation-refresh-error">
			Last state refresh failed: {displayRefreshError}. Displayed data may be stale; retry the state refresh before relying on it.
		</p>
	{/if}
	{#if displayReconcileError}
		<p class="outcome-reconcile-error" role="alert" data-testid="operation-reconcile-error">
			{displayReconcileError}
		</p>
	{/if}
	<div class="outcome-actions">
		{#if entry.operationId}
			<a
				href={taskHref}
				aria-label={`View task ${entry.operationId}`}
				data-testid="operation-link"
			>
				View task {entry.operationId}
			</a>
		{:else}
			<a href={taskHref} data-testid="operation-link">Inspect task history before retrying</a>
		{/if}
		{#if canReconcile}
			<button type="button" onclick={reconcile} disabled={reconciling} data-testid="operation-reconcile">
				{reconciling ? 'Reconciling…' : 'Reconcile status'}
			</button>
		{/if}
		{#if entry.refreshError}
			<button type="button" onclick={refreshState} disabled={refreshing} data-testid="operation-refresh">
				{refreshing ? 'Refreshing…' : 'Retry state refresh'}
			</button>
		{/if}
	</div>
</div>

<style>
	.outcome-notice {
		border: 1px solid var(--shell-line);
		border-radius: 0.35rem;
		padding: 0.75rem;
		margin-bottom: 1rem;
		font-size: var(--chv-text-sm);
	}
	.outcome-notice--success {
		border-color: var(--color-success);
		background: color-mix(in srgb, var(--color-success) 8%, transparent);
	}
	.outcome-notice--info {
		border-color: var(--color-info);
		background: color-mix(in srgb, var(--color-info) 8%, transparent);
	}
	.outcome-notice--danger {
		border-color: var(--color-danger);
		background: color-mix(in srgb, var(--color-danger) 8%, transparent);
	}
	.outcome-heading {
		display: flex;
		gap: 0.5rem;
		align-items: center;
		flex-wrap: wrap;
		margin-bottom: 0.35rem;
	}
	.outcome-label {
		font-weight: 700;
	}
	.outcome-id {
		font-family: monospace;
		font-size: 0.8em;
		word-break: break-all;
	}
	.outcome-message,
	.outcome-cause,
	.outcome-target {
		margin: 0.25rem 0;
	}
	.outcome-cause {
		display: flex;
		gap: 0.35rem;
		flex-wrap: wrap;
	}
	.outcome-actions {
		display: flex;
		gap: 0.75rem;
		align-items: center;
		flex-wrap: wrap;
	}
	.outcome-actions a {
		color: var(--color-info);
		text-decoration: underline;
	}
	.outcome-actions button {
		background: transparent;
		border: 1px solid var(--color-info);
		border-radius: 0.25rem;
		color: var(--color-info);
		cursor: pointer;
		padding: 0.15rem 0.5rem;
	}
	.outcome-actions button:disabled {
		cursor: wait;
		opacity: 0.6;
	}
	.outcome-actions a:focus-visible,
	.outcome-actions button:focus-visible {
		outline: 2px solid var(--color-info);
		outline-offset: 2px;
	}
	.outcome-reconcile-error {
		color: var(--color-danger);
		margin: 0.25rem 0;
	}
</style>

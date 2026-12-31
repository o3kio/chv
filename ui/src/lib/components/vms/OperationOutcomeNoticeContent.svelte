<script lang="ts">
	import type { OperationOutcomeEntry } from '#lib/stores/operation-outcome.svelte.ts';

	interface Props {
		entry: OperationOutcomeEntry;
		phaseLabel: string;
		guidance: string;
		message: string;
		errorCode: string | null;
		refreshError: string | null;
		reconcileError: string | null;
		causeErrorMessage: string | null;
		taskHref: string;
		canReconcile: boolean;
		reconciling: boolean;
		refreshing: boolean;
		onReconcile: () => void;
		onRefresh: () => void;
	}

	let {
		entry,
		phaseLabel,
		guidance,
		message,
		errorCode,
		refreshError,
		reconcileError,
		causeErrorMessage,
		taskHref,
		canReconcile,
		reconciling,
		refreshing,
		onReconcile,
		onRefresh
	}: Props = $props();
</script>

<div class="outcome-heading">
	<span class="outcome-label">{phaseLabel}</span>
	{#if entry.operationId}
		<code class="outcome-id" data-testid="operation-reference">{entry.operationId}</code>
	{/if}
</div>
<p class="outcome-message">{message}</p>
{#if entry.phase === 'terminal-success'}
	<p class="outcome-target">The operation completed successfully. No retry is needed.</p>
{:else if guidance}
	<p class="outcome-target" data-testid="operation-guidance">{guidance}</p>
{/if}
{#if errorCode || causeErrorMessage}
	<p class="outcome-cause">
		{#if errorCode}<span data-testid="operation-error-code">{errorCode}</span>{/if}
		{#if causeErrorMessage}<span data-testid="operation-error-message">{causeErrorMessage}</span>{/if}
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
{#if refreshError && entry.phase !== 'refresh-unknown'}
	<p class="outcome-target" data-testid="operation-refresh-error">
		Last state refresh failed: {refreshError}. Displayed data may be stale, so retry the state refresh before relying on it.
	</p>
{/if}
{#if reconcileError}
	<p class="outcome-reconcile-error" role="alert" data-testid="operation-reconcile-error">
		{reconcileError}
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
		<button type="button" onclick={onReconcile} disabled={reconciling} data-testid="operation-reconcile">
			{reconciling ? 'Reconciling…' : 'Reconcile status'}
		</button>
	{/if}
	{#if entry.refreshError}
		<button type="button" onclick={onRefresh} disabled={refreshing} data-testid="operation-refresh">
			{refreshing ? 'Refreshing…' : 'Retry state refresh'}
		</button>
	{/if}
</div>

<style>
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

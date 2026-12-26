<script lang="ts">
	import type { MaintenanceRehomePlanView } from '#lib/webui/maintenance.ts';

	interface Props {
		plan: MaintenanceRehomePlanView;
	}

	let { plan }: Props = $props();
</script>

<div class="rehome-plan" data-testid="rehome-plan">
	<div class="plan-title">
		<span>{plan.state}</span>
		<span class="plan-id">{plan.planId}</span>
	</div>
	<p class="rehome-meta">
		Reason: {plan.reason || '—'} · Requested by {plan.requestedBy ?? '—'} · {plan.requestedAt}
	</p>
	{#if plan.targetNodeId}
		<p class="rehome-meta">Target host: {plan.targetNodeId}</p>
	{/if}
	{#if plan.operationId}
		<p class="rehome-meta">Operation: {plan.operationId}</p>
	{/if}
	{#if plan.allowWorkloadStop}
		<p class="rehome-meta">
			Stop opt-in recorded; preflight-clean migratable instances still follow the re-home path,
			preflight-refused or Blocked entries are explicitly stopped, and failed/rolled-back/cancelled
			outcomes are neither migrated nor stopped.
		</p>
	{/if}
	{#if plan.refusalCode || plan.refusalReason}
		<p class="rehome-refusal">
			Refusal: {plan.refusalCode ?? 'unknown'}{plan.refusalReason
				? ` — ${plan.refusalReason}`
				: ''}
		</p>
	{/if}
	{#if plan.errorMessage}
		<p class="rehome-refusal">Error: {plan.errorMessage}</p>
	{/if}
	{#if plan.nodeEmptyProofPresent}
		<p class="rehome-meta">
			Node-empty proof recorded {plan.nodeEmptyProofRecordedAt} (fresh until
			{plan.nodeEmptyProofFreshUntil}).
		</p>
	{/if}
	{#if plan.nodeEmptyProofEvidenceTruncated}
		<p class="rehome-hint">
			Node-empty proof evidence is truncated or redacted in this status response; omitted or
			withheld fields are not shown.
		</p>
	{/if}
	{#if plan.cancelRequestedAt !== '—'}
		<p class="rehome-meta">
			Cancel requested {plan.cancelRequestedAt} by {plan.cancelRequestedBy ?? '—'}{plan.cancelReason
				? ` — ${plan.cancelReason}`
				: ''}
		</p>
	{/if}
	{#if plan.cancelledAt !== '—'}
		<p class="rehome-meta">Cancelled {plan.cancelledAt} by {plan.cancelledBy ?? '—'}</p>
	{/if}
	{#if plan.resolvedAt !== '—'}
		<p class="rehome-meta">
			Resolved {plan.resolvedAt} by {plan.resolvedBy ?? '—'}{plan.resolutionReason
				? ` — ${plan.resolutionReason}`
				: ''}
		</p>
	{/if}
	{#if plan.resumedAt !== '—'}
		<p class="rehome-meta">
			Resumed {plan.resumedAt} by {plan.resumedBy ?? '—'}{plan.resumeReason
				? ` — ${plan.resumeReason}`
				: ''}
		</p>
	{/if}
	{#if plan.completedAt !== '—'}
		<p class="rehome-meta">Completed {plan.completedAt}</p>
	{/if}

	<p class="entries-title">
		Entries ({plan.entriesTruncated
			? `${plan.entries.length} of ${plan.entryCount} shown`
			: plan.entryCount})
	</p>
	{#if plan.entries.length === 0}
		<p class="rehome-hint">No entries are recorded for this plan.</p>
	{/if}
	{#each plan.entries as entry (entry.vmId)}
		<div class="rehome-entry" data-testid="rehome-entry">
			<span class="entry-state">{entry.vmId} · {entry.state}</span>
			{#if entry.destinationNodeId}
				<span>Destination: {entry.destinationNodeId}</span>
			{/if}
			{#if entry.operationId}
				<span>Operation: {entry.operationId}</span>
			{/if}
			{#if entry.migrationId}
				<span>Migration: {entry.migrationId}</span>
			{/if}
			{#if entry.refusalCode || entry.refusalReason}
				<span class="rehome-refusal">
					Refusal: {entry.refusalCode ?? 'unknown'}{entry.refusalReason
						? ` — ${entry.refusalReason}`
						: ''}
				</span>
			{/if}
			{#if entry.errorMessage}
				<span class="rehome-refusal">Error: {entry.errorMessage}</span>
			{/if}
			{#if entry.preflightReportPresent}
				<span>Preflight report recorded{entry.preflightTruncated ? ' (truncated)' : ''}</span>
			{/if}
			{#if entry.startedAt !== '—'}
				<span>Started: {entry.startedAt}</span>
			{/if}
			{#if entry.completedAt !== '—'}
				<span>Completed: {entry.completedAt}</span>
			{/if}
		</div>
	{/each}
	{#if plan.entriesTruncated}
		<p class="rehome-hint">
			Only the first {plan.entries.length} of {plan.entryCount} entries are shown.
		</p>
	{/if}
</div>

<style>
	.rehome-plan {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
		padding: 0.45rem 0.6rem;
		border: 1px solid var(--shell-line);
		border-radius: 0.25rem;
		background: var(--bg-surface);
	}

	.plan-title {
		display: flex;
		flex-wrap: wrap;
		gap: 0.4rem;
		font-size: 11px;
		font-weight: 700;
		color: var(--chv-color-neutral-900);
	}

	.plan-id {
		font-family: var(--chv-font-mono, monospace);
		font-weight: 500;
		font-size: 10px;
		color: var(--chv-color-neutral-500);
	}

	.rehome-meta,
	.rehome-hint,
	.rehome-refusal,
	.entries-title {
		margin: 0;
		font-size: 10px;
		line-height: 1.45;
		color: var(--shell-text-secondary);
	}

	.rehome-refusal {
		color: var(--chv-color-danger, #b91c1c);
	}

	.entries-title {
		margin-top: 0.2rem;
		font-weight: 700;
		color: var(--shell-text);
	}

	.rehome-entry {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem 0.6rem;
		padding: 0.3rem 0.4rem;
		border-radius: 0.2rem;
		background: var(--bg-surface-muted);
		font-size: 10px;
		color: var(--shell-text-secondary);
	}

	.entry-state {
		font-weight: 700;
		color: var(--shell-text);
	}
</style>

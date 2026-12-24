<script lang="ts">
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import { sanitizeDiagnosticText } from '#lib/webui/task-detail.ts';
	import {
		BULK_PHASE_LABELS,
		bulkActionMeta,
		bulkPhaseStatusTone,
		bulkTaskInvestigationHref,
		instanceCountLabel,
		resolveBulkTargetView,
		summarizeBulkPhases,
		type BulkVmTargetResult
	} from '#lib/webui/vm-bulk-actions.ts';
	import type { BulkVmRunInfo } from '#lib/webui/vm-bulk-controller.svelte.ts';

	interface Props {
		run: BulkVmRunInfo;
		results: BulkVmTargetResult[];
		isSubmitting: boolean;
		hasQueued: boolean;
		retryableIds: string[];
		onStopSubmissions: () => void;
		onRetryRejected: (vmIds?: string[]) => void;
		onDismiss: () => void;
	}

	let {
		run,
		results,
		isSubmitting,
		hasQueued,
		retryableIds,
		onStopSubmissions,
		onRetryRejected,
		onDismiss
	}: Props = $props();

	const meta = $derived(bulkActionMeta(run.action));
	const views = $derived(
		results.map((result) => resolveBulkTargetView(result, operationOutcomes.entries))
	);
	const summary = $derived(summarizeBulkPhases(views.map((view) => view.phase)));
	const retryableSet = $derived(new Set(retryableIds));
	const retryableCount = $derived(retryableIds.length);
	const runDetails = $derived(
		[
			run.action === 'migrate' && run.targetNodeId ? `target ${run.targetNodeId}` : '',
			run.action === 'snapshot' && run.snapshotName ? `snapshot name ${run.snapshotName}` : ''
		]
			.filter(Boolean)
			.join(' · ')
	);
	const runScope = $derived(
		`${meta.actionLabel} · ${instanceCountLabel(run.selectedCount)} selected on this page · ${run.skipped.length} skipped during preflight${runDetails ? ` · ${runDetails}` : ''}${run.retryCount > 0 ? ` · retry ${run.retryCount}` : ''}`
	);
	const toneClasses: Record<string, string> = {
		success: 'border-(--status-healthy-border)',
		info: 'border-(--status-unknown-border)',
		warning: 'border-(--status-warning-border)',
		danger: 'border-(--status-failed-border)',
		neutral: 'border-(--shell-line)'
	};
</script>

<section
	class="rounded-[0.45rem] border bg-(--shell-surface) p-3 text-(length:--chv-text-sm) text-(--shell-text-secondary) {toneClasses[summary.tone]}"
	aria-label="Bulk action results"
	data-testid="bulk-action-results"
	data-action={run.action}
	data-tone={summary.tone}
	data-mixed={summary.mixed}
>
	<div class="flex flex-wrap items-start justify-between gap-2">
		<div class="min-w-0">
			<h2 class="m-0 text-(length:--chv-text-sm) font-semibold text-(--shell-text)">
				Bulk action results
			</h2>
			<p class="m-0 mt-0.5 text-(length:--chv-text-xs)" data-testid="bulk-results-scope">{runScope}</p>
		</div>
		<div class="flex flex-wrap gap-1.5">
			{#if isSubmitting}
				<Button
					variant="secondary"
					size="sm"
					disabled={!hasQueued}
					onclick={onStopSubmissions}
					data-testid="bulk-stop-submissions"
				>
					Stop submissions
				</Button>
			{/if}
			{#if retryableCount > 0 && !isSubmitting}
				<Button
					variant="secondary"
					size="sm"
					onclick={() => onRetryRejected()}
					data-testid="bulk-retry-rejected"
				>
					Retry {instanceCountLabel(retryableCount)}
				</Button>
			{/if}
			{#if !isSubmitting}
				<Button variant="ghost" size="sm" onclick={onDismiss} data-testid="bulk-dismiss-results">
					Dismiss results
				</Button>
			{/if}
		</div>
	</div>

	<div class="mt-2" role="status" aria-live="polite" data-testid="bulk-results-summary">
		<p class="m-0 font-semibold text-(--shell-text)" data-testid="bulk-results-headline">
			{summary.headline}
		</p>
		<p class="m-0 text-(length:--chv-text-xs)" data-testid="bulk-results-detail">{summary.detail}</p>
	</div>

	{#if isSubmitting}
		<p class="m-0 mt-1.5 text-(length:--chv-text-xs) text-(--shell-text-muted)" data-testid="bulk-stop-note">
			Stop submissions only prevents queued requests from being sent. In-flight requests and accepted
			tasks continue; accepted work is not cancelled.
		</p>
	{/if}

	<ul class="m-0 mt-2.5 list-none space-y-2 p-0">
		{#each views as view (view.result.vmId)}
			<li
				class="rounded-sm border border-(--shell-line) bg-(--shell-surface-muted) p-2.5"
				data-testid="bulk-result-item"
				data-vm-id={view.result.vmId}
				data-phase={view.phase}
				data-attempt={view.result.attempt}
			>
				<div class="flex flex-wrap items-start justify-between gap-2">
					<div class="min-w-0 break-words">
						<span class="font-semibold text-(--shell-text)">{view.result.name}</span>
						<code class="ml-1.5 text-(length:--chv-text-xs) text-(--shell-text-muted)"
							>{view.result.vmId}</code
						>
						{#if view.result.attempt > 1}
							<span class="ml-1.5 text-(length:--chv-text-xs)">Attempt {view.result.attempt}</span>
						{/if}
					</div>
					<span data-testid="bulk-result-phase">
						<StatusBadge
							label={BULK_PHASE_LABELS[view.phase]}
							tone={bulkPhaseStatusTone(view.phase)}
						/>
					</span>
				</div>
				<p class="m-0 mt-1 break-words" data-testid="bulk-result-message">
					{sanitizeDiagnosticText(view.message) ?? view.message}
				</p>
				{#if view.errorCode || view.errorMessage}
					<p class="m-0 mt-1 break-words text-(length:--chv-text-xs)">
						{#if view.errorCode}
							<code data-testid="bulk-result-error-code">{sanitizeDiagnosticText(view.errorCode)}</code>
						{/if}
						{#if view.errorMessage}
							<span data-testid="bulk-result-error-message">
								{sanitizeDiagnosticText(view.errorMessage)}
							</span>
						{/if}
					</p>
				{/if}
				<div class="mt-1.5 flex flex-wrap items-center gap-3 text-(length:--chv-text-xs)">
					{#if view.taskHref && view.operationId}
						<a
							href={view.taskHref}
							class="font-medium text-(--color-info) underline"
							aria-label={`View task ${view.operationId}`}
							data-testid="bulk-result-task-link"
						>
							View task {view.operationId}
						</a>
					{/if}
					{#if ['terminal-failure', 'terminal-cancelled', 'rejected', 'ambiguous', 'refresh-unknown'].includes(view.phase)}
						<a
							href={bulkTaskInvestigationHref(view.result.vmId)}
							class="text-(--shell-text-secondary) underline"
							data-testid="bulk-result-investigate"
						>
							Inspect task history for {view.result.vmId}
						</a>
					{/if}
					{#if view.retryable && retryableSet.has(view.result.vmId) && !isSubmitting}
						<button
							type="button"
							class="cursor-pointer rounded-sm border border-(--shell-line) bg-(--shell-surface) px-2 py-0.5 font-medium text-(--shell-text) hover:bg-(--content-hover) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
							onclick={() => onRetryRejected([view.result.vmId])}
							data-testid="bulk-result-retry"
						>
							Retry {view.result.name}
						</button>
					{/if}
				</div>
			</li>
		{/each}
	</ul>

	{#if run.skipped.length > 0}
		<div class="mt-2.5" data-testid="bulk-results-skipped">
			<p class="m-0 text-(length:--chv-text-xs) font-semibold uppercase tracking-wider text-(--shell-text-muted)">
				Skipped during preflight — no request sent ({instanceCountLabel(run.skipped.length)})
			</p>
			<ul class="m-0 mt-1 list-disc space-y-1 pl-5 text-(length:--chv-text-xs)">
				{#each run.skipped as item (item.vmId)}
					<li class="break-words">{item.name} ({item.vmId}) — {item.reason}</li>
				{/each}
			</ul>
		</div>
	{/if}
</section>

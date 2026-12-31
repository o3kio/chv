<script lang="ts">
	import { operationOutcomes, type OperationOutcomeEntry } from '#lib/stores/operation-outcome.svelte.ts';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import { getStoredToken } from '#lib/api/client.ts';
	import {
		ONLINE_RESIZE_PARTIAL_GUIDANCE,
		ONLINE_RESIZE_PARTIAL_LABEL,
		RETRY_PENDING_GUIDANCE,
		RETRY_PENDING_LABEL,
		isPartialOnlineResizeOutcome,
		isRetryPendingStatus,
		operationRetryGuidance,
		partialOnlineResizeErrorMessage,
		sanitizeOutcomeDisplay
	} from '#lib/webui/operation-outcome.ts';
	import { taskDetailHref } from '#lib/webui/tasks.ts';
	import OperationOutcomeNoticeContent from './OperationOutcomeNoticeContent.svelte';
	interface Props {
		entry: OperationOutcomeEntry;
		fallbackTarget?: string;
	}

	let { entry, fallbackTarget = '' }: Props = $props();
	let reconciling = $state(false);
	let refreshing = $state(false);
	let reconcileError = $state('');
	const entryIdentity = $derived(`${entry.key}:${entry.operationId ?? ''}:${entry.phase}`);
	const partialResize = $derived(
		isPartialOnlineResizeOutcome(entry.recordedStatus, entry.errorCode, entry.action)
	);
	const retryPending = $derived(isRetryPendingStatus(entry.recordedStatus));
	const guidance = $derived(
		partialResize
			? ONLINE_RESIZE_PARTIAL_GUIDANCE
			: retryPending
				? RETRY_PENDING_GUIDANCE
				: operationRetryGuidance(entry.phase)
	);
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

	const phaseLabel = $derived(
		partialResize
			? ONLINE_RESIZE_PARTIAL_LABEL
			: retryPending
				? RETRY_PENDING_LABEL
				: labels[entry.phase]
	);
	const tone = $derived(
		entry.phase === 'terminal-success'
			? 'success'
			: partialResize || retryPending
				? 'warning'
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
	const display = $derived(sanitizeOutcomeDisplay(entry, reconcileError));
	const causeErrorMessage = $derived(
		partialOnlineResizeErrorMessage(display.errorCode, display.errorMessage)
	);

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
					reconcileError = `Task ${entry.operationId} was not found. Inspect task history before retrying.`;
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
	<OperationOutcomeNoticeContent
		{entry}
		{phaseLabel}
		{guidance}
		message={display.message}
		errorCode={display.errorCode}
		causeErrorMessage={causeErrorMessage}
		refreshError={display.refreshError}
		reconcileError={display.reconcileError}
		{taskHref}
		{canReconcile}
		{reconciling}
		{refreshing}
		onReconcile={reconcile}
		onRefresh={refreshState}
	/>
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
	.outcome-notice--warning {
		border-color: var(--status-warning-border);
		background: var(--status-warning-bg);
	}
	.outcome-notice--danger {
		border-color: var(--color-danger);
		background: color-mix(in srgb, var(--color-danger) 8%, transparent);
	}
</style>

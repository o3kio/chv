/**
 * Pure preflight, summary, and display helpers for bounded bulk instance
 * actions (#1129). The supported surface is deliberately limited to Start
 * and graceful Shutdown through the existing per-resource mutateVm contract.
 */
import type { InstanceActionCapabilities } from '#lib/api/types.ts';
import type { VmListItem } from '#lib/bff/types.ts';
import { resolveInstanceActions } from '#lib/shell/instance-actions.ts';
import { ACTION_LABELS } from '#lib/shell/operator-vocabulary.ts';
import { actionPowerState } from '#lib/webui/vm-detail-power.ts';
import { taskDetailHref } from '#lib/webui/tasks.ts';

export type BulkVmAction = 'start' | 'shutdown';
export type BulkVmApiAction = 'start' | 'stop';

export const BULK_VM_CONCURRENCY = 3;

export interface BulkVmActionMeta {
	action: BulkVmAction;
	actionLabel: string;
	apiAction: BulkVmApiAction;
	verb: string;
	warning: string;
}

export const BULK_VM_ACTION_META: Record<BulkVmAction, BulkVmActionMeta> = {
	start: {
		action: 'start',
		actionLabel: ACTION_LABELS.startInstance,
		apiAction: 'start',
		verb: 'Start',
		warning:
			'Starts each eligible selected instance. A guest is not running until its task completes. This does not affect unselected instances, other pages, or all matching instances.'
	},
	shutdown: {
		action: 'shutdown',
		actionLabel: ACTION_LABELS.shutdownInstance,
		apiAction: 'stop',
		verb: 'Shutdown',
		warning:
			'Requests a graceful guest shutdown for each eligible selected instance. An instance is not stopped until its task completes. This is not a force power-off and does not delete instances or affect unselected instances or other pages.'
	}
};

export interface VmBulkPreflightContext {
	role?: string | null;
	roleResolved?: boolean;
	capabilities?: InstanceActionCapabilities;
}

export interface VmBulkPreflightItem {
	vmId: string;
	name: string;
	action: BulkVmAction;
	apiAction: BulkVmApiAction;
	eligible: boolean;
	reason?: string;
	powerState: string;
}

export interface VmBulkPreflight {
	action: BulkVmAction;
	selectedCount: number;
	selected: VmBulkPreflightItem[];
	eligible: VmBulkPreflightItem[];
	skipped: VmBulkPreflightItem[];
}

export function bulkActionMeta(action: BulkVmAction): BulkVmActionMeta {
	return BULK_VM_ACTION_META[action];
}

export function instanceCountLabel(count: number): string {
	return `${count} ${count === 1 ? 'instance' : 'instances'}`;
}

/** Preflight selected visible rows using the existing single-resource rules. */
export function preflightBulkVmAction(
	action: BulkVmAction,
	selectedItems: VmListItem[],
	context: VmBulkPreflightContext = {}
): VmBulkPreflight {
	const meta = bulkActionMeta(action);
	const seen = new Set<string>();
	const selected: VmBulkPreflightItem[] = [];

	for (const item of selectedItems) {
		if (!item?.vm_id || seen.has(item.vm_id)) continue;
		seen.add(item.vm_id);
		const powerState = actionPowerState(item);
		const definition = resolveInstanceActions({
			status: powerState,
			role: context.role,
			roleResolved: context.roleResolved,
			capabilities: context.capabilities
		}).find((candidate) => candidate.id === action);
		const eligible = definition?.enabled === true;
		selected.push({
			vmId: item.vm_id,
			name: item.name || item.vm_id,
			action,
			apiAction: meta.apiAction,
			eligible,
			reason: eligible
				? undefined
				: (definition?.disabledReason ?? `${meta.actionLabel} is unavailable for this instance`),
			powerState
		});
	}

	return {
		action,
		selectedCount: selected.length,
		selected,
		eligible: selected.filter((item) => item.eligible),
		skipped: selected.filter((item) => !item.eligible)
	};
}

export type BulkVmTargetPhase =
	| 'queued'
	| 'submitting'
	| 'accepted'
	| 'terminal-success'
	| 'terminal-failure'
	| 'terminal-cancelled'
	| 'rejected'
	| 'ambiguous'
	| 'refresh-unknown'
	| 'not-submitted';

export interface BulkVmTargetResult {
	vmId: string;
	name: string;
	action: BulkVmAction;
	apiAction: BulkVmApiAction;
	phase: BulkVmTargetPhase;
	operationId?: string | null;
	outcomeKey?: string | null;
	message: string;
	errorCode?: string | null;
	errorMessage?: string | null;
	attempt: number;
	updatedAt: number;
}

export interface BulkVmOutcomeEntryLike {
	key: string;
	operationId: string | null;
	phase: string;
	message: string;
	errorCode?: string | null;
	errorMessage?: string | null;
}

export interface BulkVmTargetView {
	result: BulkVmTargetResult;
	phase: BulkVmTargetPhase;
	operationId: string | null;
	taskHref: string | null;
	message: string;
	errorCode: string | null;
	errorMessage: string | null;
	retryable: boolean;
}

function mapOperationPhase(phase: string): BulkVmTargetPhase | null {
	switch (phase) {
		case 'submitting':
			return 'submitting';
		case 'accepted-running':
			return 'accepted';
		case 'terminal-success':
		case 'terminal-failure':
		case 'terminal-cancelled':
		case 'rejected':
		case 'ambiguous':
		case 'refresh-unknown':
			return phase;
		default:
			return null;
	}
}

/**
 * Resolve a target's live phase from the shared operation-outcome store so
 * accepted tasks reflect terminal updates without fabricating completion.
 */
export function resolveBulkTargetView(
	result: BulkVmTargetResult,
	entries: readonly BulkVmOutcomeEntryLike[]
): BulkVmTargetView {
	const entry =
		(result.operationId
			? entries.find((candidate) => candidate.operationId === result.operationId)
			: undefined) ??
		(result.outcomeKey
			? entries.find((candidate) => candidate.key === result.outcomeKey)
			: undefined);
	const mapped = entry ? mapOperationPhase(entry.phase) : null;
	const useEntry = entry && mapped && result.phase !== 'queued' && result.phase !== 'not-submitted';
	const phase = useEntry ? (mapped ?? result.phase) : result.phase;
	const operationId = useEntry
		? (entry?.operationId ?? result.operationId ?? null)
		: (result.operationId ?? null);
	const message = useEntry && entry?.message ? entry.message : result.message;
	const errorCode = (useEntry ? entry?.errorCode : result.errorCode) ?? null;
	const errorMessage = (useEntry ? entry?.errorMessage : result.errorMessage) ?? null;
	return {
		result,
		phase,
		operationId,
		taskHref: operationId ? taskDetailHref(operationId) : null,
		message,
		errorCode,
		errorMessage,
		retryable: phase === 'rejected' && !operationId
	};
}

export const BULK_PHASE_LABELS: Record<BulkVmTargetPhase, string> = {
	queued: 'Queued',
	submitting: 'Submitting',
	accepted: 'Accepted — pending',
	'terminal-success': 'Completed',
	'terminal-failure': 'Failed',
	'terminal-cancelled': 'Cancelled',
	rejected: 'Rejected',
	ambiguous: 'Outcome unknown',
	'refresh-unknown': 'State refresh unknown',
	'not-submitted': 'Not submitted'
};

export type BulkPhaseTone = 'success' | 'warning' | 'danger' | 'neutral' | 'info';

export function bulkPhaseTone(phase: BulkVmTargetPhase): BulkPhaseTone {
	if (phase === 'terminal-success') return 'success';
	if (phase === 'queued' || phase === 'submitting' || phase === 'accepted' || phase === 'not-submitted') {
		return phase === 'not-submitted' ? 'neutral' : 'info';
	}
	if (phase === 'terminal-cancelled') return 'warning';
	return 'danger';
}

export function bulkPhaseStatusTone(phase: BulkVmTargetPhase): 'healthy' | 'warning' | 'failed' | 'unknown' {
	if (phase === 'terminal-success') return 'healthy';
	if (phase === 'terminal-cancelled' || phase === 'queued' || phase === 'submitting' || phase === 'accepted') {
		return 'warning';
	}
	if (phase === 'not-submitted') return 'unknown';
	return 'failed';
}

export interface BulkVmSummaryCounts {
	total: number;
	queued: number;
	submitting: number;
	accepted: number;
	completed: number;
	failed: number;
	cancelled: number;
	rejected: number;
	ambiguous: number;
	refreshUnknown: number;
	notSubmitted: number;
}

export interface BulkVmSummary {
	counts: BulkVmSummaryCounts;
	pendingCount: number;
	settledCount: number;
	headline: string;
	detail: string;
	tone: BulkPhaseTone;
	mixed: boolean;
}

/** Truthful per-run summary; accepted/pending work is never reported complete. */
export function summarizeBulkPhases(phases: readonly BulkVmTargetPhase[]): BulkVmSummary {
	const counts: BulkVmSummaryCounts = {
		total: phases.length,
		queued: 0,
		submitting: 0,
		accepted: 0,
		completed: 0,
		failed: 0,
		cancelled: 0,
		rejected: 0,
		ambiguous: 0,
		refreshUnknown: 0,
		notSubmitted: 0
	};
	for (const phase of phases) {
		if (phase === 'queued') counts.queued += 1;
		else if (phase === 'submitting') counts.submitting += 1;
		else if (phase === 'accepted') counts.accepted += 1;
		else if (phase === 'terminal-success') counts.completed += 1;
		else if (phase === 'terminal-failure') counts.failed += 1;
		else if (phase === 'terminal-cancelled') counts.cancelled += 1;
		else if (phase === 'rejected') counts.rejected += 1;
		else if (phase === 'ambiguous') counts.ambiguous += 1;
		else if (phase === 'refresh-unknown') counts.refreshUnknown += 1;
		else if (phase === 'not-submitted') counts.notSubmitted += 1;
	}
	const pendingCount = counts.queued + counts.submitting + counts.accepted;
	const unsuccessful =
		counts.failed +
		counts.cancelled +
		counts.rejected +
		counts.ambiguous +
		counts.refreshUnknown +
		counts.notSubmitted;
	const settledCount = counts.total - pendingCount;
	const distinctGroups =
		(counts.completed > 0 ? 1 : 0) +
		(counts.failed > 0 ? 1 : 0) +
		(counts.cancelled > 0 ? 1 : 0) +
		(counts.rejected > 0 ? 1 : 0) +
		(counts.ambiguous > 0 ? 1 : 0) +
		(counts.refreshUnknown > 0 ? 1 : 0) +
		(counts.notSubmitted > 0 ? 1 : 0);
	const mixed = (pendingCount > 0 && (counts.completed > 0 || unsuccessful > 0)) || distinctGroups > 1;

	const detailParts: string[] = [];
	if (counts.queued) detailParts.push(`${counts.queued} queued`);
	if (counts.submitting) detailParts.push(`${counts.submitting} submitting`);
	if (counts.accepted) detailParts.push(`${counts.accepted} accepted — pending`);
	if (counts.completed) detailParts.push(`${counts.completed} completed`);
	if (counts.failed) detailParts.push(`${counts.failed} failed`);
	if (counts.cancelled) detailParts.push(`${counts.cancelled} cancelled`);
	if (counts.rejected) detailParts.push(`${counts.rejected} rejected`);
	if (counts.ambiguous) detailParts.push(`${counts.ambiguous} outcome unknown`);
	if (counts.refreshUnknown) detailParts.push(`${counts.refreshUnknown} state refresh unknown`);
	if (counts.notSubmitted) detailParts.push(`${counts.notSubmitted} not submitted`);

	let headline = 'No bulk requests';
	let tone: BulkPhaseTone = 'neutral';
	if (counts.total > 0) {
		if (pendingCount > 0) {
			if (mixed) {
				headline = 'Mixed outcomes — some requested work is still pending';
				tone = 'warning';
			} else if (counts.accepted === counts.total) {
				headline = 'Accepted — pending completion';
				tone = 'info';
			} else {
				headline = 'Submitting requests…';
				tone = 'info';
			}
		} else if (counts.completed === counts.total) {
			headline = 'All requests completed';
			tone = 'success';
		} else if (mixed) {
			headline = 'Mixed outcomes';
			tone = 'warning';
		} else if (counts.notSubmitted === counts.total) {
			headline = 'Submissions stopped — no requests sent';
			tone = 'neutral';
		} else if (counts.rejected === counts.total) {
			headline = 'Requests rejected';
			tone = 'danger';
		} else if (counts.failed === counts.total) {
			headline = 'Requests failed';
			tone = 'danger';
		} else if (counts.ambiguous === counts.total) {
			headline = 'Outcome unknown';
			tone = 'danger';
		} else if (counts.refreshUnknown === counts.total) {
			headline = 'State refresh unknown';
			tone = 'danger';
		} else if (counts.cancelled === counts.total) {
			headline = 'Requests cancelled';
			tone = 'warning';
		}
	}

	return {
		counts,
		pendingCount,
		settledCount,
		headline,
		detail: detailParts.length > 0 ? `${detailParts.join(' · ')} · ${counts.total} total` : '0 total',
		tone,
		mixed
	};
}

export function bulkTaskInvestigationHref(vmId: string): string {
	return `/tasks?query=${encodeURIComponent(vmId)}`;
}

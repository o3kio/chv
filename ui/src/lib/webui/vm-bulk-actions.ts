/**
 * Pure preflight, summary, and display helpers for bounded bulk instance
 * actions (#1129, #1211). Supported actions are Start, graceful Shutdown,
 * Delete, stop-the-world Migrate, and Snapshot through the existing
 * per-resource BFF contracts. Bulk actions never invent a live-migration,
 * fallback-host, or per-VM snapshot-suffix behavior.
 */
import type { InstanceActionCapabilities } from '#lib/api/types.ts';
import type { NodeListItem, VmListItem } from '#lib/bff/types.ts';
import { resolveInstanceActions } from '#lib/shell/instance-actions.ts';
import { ACTION_LABELS } from '#lib/shell/operator-vocabulary.ts';
import { actionPowerState } from '#lib/webui/vm-detail-power.ts';
import { taskDetailHref } from '#lib/webui/tasks.ts';
import { vmOperationContext } from '#lib/webui/vm-operation-context.ts';
import type { OperationContext } from '#lib/webui/operation-outcome.ts';

export type BulkVmAction = 'start' | 'shutdown' | 'delete' | 'migrate' | 'snapshot';
export type BulkVmApiAction = 'start' | 'stop' | 'delete' | 'migrate' | 'snapshot';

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
	},
	delete: {
		action: 'delete',
		actionLabel: ACTION_LABELS.deleteInstance,
		apiAction: 'delete',
		verb: 'Delete',
		warning:
			'Permanently removes each eligible selected instance from active inventory and detaches its disks. Deleting an instance does not delete its volumes or their data. This cannot be undone and does not affect unselected instances, other pages, or all matching instances.'
	},
	migrate: {
		action: 'migrate',
		actionLabel: ACTION_LABELS.migrateInstance,
		apiAction: 'migrate',
		verb: 'Migrate',
		warning:
			'Migrates each eligible selected instance to the selected target host. Migration is stop-the-world: the instance is paused first and stays unreachable for the full transfer. Live migration is not available, and there is no fallback to another host. Instances already on the target host are skipped.'
	},
	snapshot: {
		action: 'snapshot',
		actionLabel: 'Create snapshot',
		apiAction: 'snapshot',
		verb: 'Snapshot',
		warning:
			'Creates one snapshot per eligible selected instance using the same explicit snapshot name for every target. A snapshot is not available until its task completes. Snapshots of running instances may not be crash-consistent. This does not affect unselected instances or other pages.'
	}
};

export interface VmBulkPreflightContext {
	role?: string | null;
	roleResolved?: boolean;
	capabilities?: InstanceActionCapabilities;
	/** Explicit migration target host selected by the operator. */
	migrateTargetNodeId?: string | null;
	/** Non-null when migration must stay disabled (loading, load failure, no target, etc.). */
	migrateTargetUnavailableReason?: string | null;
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

export interface BulkVmMigrateTargetOption {
	nodeId: string;
	name: string;
	label: string;
}

export function bulkActionMeta(action: BulkVmAction): BulkVmActionMeta {
	return BULK_VM_ACTION_META[action];
}

export function instanceCountLabel(count: number): string {
	return `${count} ${count === 1 ? 'instance' : 'instances'}`;
}

/** Filter node inventory down to schedulable migration targets (host labels). */
export function bulkMigrateTargetOptions(
	nodes: readonly NodeListItem[]
): BulkVmMigrateTargetOption[] {
	const seen = new Set<string>();
	const options: BulkVmMigrateTargetOption[] = [];
	for (const node of nodes) {
		const nodeId = node?.node_id?.trim();
		if (!nodeId || seen.has(nodeId) || node.schedulable !== true) continue;
		seen.add(nodeId);
		const name = node.name?.trim() || nodeId;
		options.push({ nodeId, name, label: `${name} (${nodeId})` });
	}
	return options;
}

/** One shared explicit snapshot name is required per bulk run. */
export function validateBulkSnapshotName(name: string | null | undefined): string | null {
	if (typeof name !== 'string' || name.trim().length === 0) return 'Snapshot name is required';
	return null;
}

export function normalizeBulkSnapshotName(name: string): string {
	return name.trim();
}

/** Shared role/manage gate used for actions not present in resolveInstanceActions. */
function snapshotPermissionReason(context: VmBulkPreflightContext): string | undefined {
	if (context.roleResolved === false) return 'Checking permissions...';
	const role = typeof context.role === 'string' ? context.role.trim().toLowerCase() : '';
	if (role === 'viewer') return 'Requires operator or admin role';
	if (role !== 'admin' && role !== 'operator') return 'Role not confirmed; sign in again';
	if (context.capabilities?.manage === false) {
		return 'Lifecycle actions are unavailable for this session';
	}
	return undefined;
}

function migrateTargetReason(context: VmBulkPreflightContext): string | null {
	const unavailable = context.migrateTargetUnavailableReason?.trim();
	if (unavailable) return unavailable;
	if (!context.migrateTargetNodeId?.trim()) return 'Select a target host to enable migration';
	return null;
}

/** Operation context for each bulk action, including the existing CreateSnapshot shape. */
export function bulkVmOperationContext(
	action: BulkVmAction,
	target: { id?: string; name?: string }
): Partial<OperationContext> {
	if (action === 'snapshot') {
		return {
			action: 'CreateSnapshot',
			actionLabel: 'Create snapshot',
			targetKind: 'vm',
			targetId: target.id,
			targetLabel: target.name ?? target.id,
			pendingNote: 'The snapshot is not available until the task completes.',
			expectOperationReference: true
		};
	}
	return vmOperationContext(action, target);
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
	const migrateTargetNodeId = context.migrateTargetNodeId?.trim() ?? '';

	for (const item of selectedItems) {
		if (!item?.vm_id || seen.has(item.vm_id)) continue;
		seen.add(item.vm_id);
		const powerState = actionPowerState(item);
		let eligible = false;
		let reason: string | undefined;

		if (action === 'snapshot') {
			const gate = snapshotPermissionReason(context);
			eligible = gate === undefined;
			reason = gate;
		} else {
			const definition = resolveInstanceActions({
				status: powerState,
				role: context.role,
				roleResolved: context.roleResolved,
				capabilities: context.capabilities
			}).find((candidate) => candidate.id === action);
			eligible = definition?.enabled === true;
			reason = eligible
				? undefined
				: (definition?.disabledReason ?? `${meta.actionLabel} is unavailable for this instance`);

			if (eligible && action === 'migrate') {
				const targetReason = migrateTargetReason(context);
				if (targetReason) {
					eligible = false;
					reason = targetReason;
				} else if (item.node_id === migrateTargetNodeId) {
					eligible = false;
					reason = `Already on target host ${migrateTargetNodeId}`;
				}
			}
		}

		selected.push({
			vmId: item.vm_id,
			name: item.name || item.vm_id,
			action,
			apiAction: meta.apiAction,
			eligible,
			reason,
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

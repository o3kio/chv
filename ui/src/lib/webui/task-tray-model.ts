/**
 * Bounded, deduplicated task-tray view model (#1126).
 *
 * The tray combines authorized `/v1/tasks` rows with in-session operation
 * outcomes so an accepted operation is immediately visible even before the
 * next list refresh, while terminal outcomes suppress stale active rows.
 */
import type { TaskListItem } from '#lib/bff/types.ts';
import { normalizeRecordedStatus } from '#lib/webui/operation-outcome.ts';
import { sanitizeDiagnosticText } from '#lib/webui/task-detail.ts';
import { normalizeTaskStatus } from '#lib/webui/tasks.ts';

export interface TaskTrayItem {
	task_id: string;
	status: string;
	operation: string;
	resource_kind: string;
	resource_id: string;
	resource_name?: string;
	actor?: string;
	started_unix_ms?: number | null;
	finished_unix_ms?: number | null;
	error_code?: string | null;
	error_message?: string | null;
}

export interface TaskTrayOutcomeLike {
	operationId: string | null;
	phase: string;
	action: string;
	targetKind?: string;
	targetId?: string;
	targetLabel?: string;
	recordedStatus?: string | null;
	errorCode?: string | null;
	errorMessage?: string | null;
	createdAt: number;
	updatedAt: number;
}

export interface TaskTrayServerTotals {
	activeCount?: number;
	failureCount?: number;
}

export interface TaskTrayView {
	active: TaskTrayItem[];
	recentFailures: TaskTrayItem[];
	activeCount: number;
	failureCount: number;
}

export const MAX_TRAY_ACTIVE = 5;
export const MAX_TRAY_FAILURES = 5;
/** BFF clamps task list page_size to 1..200; each tray query stays bounded. */
export const MAX_TRAY_TASKS = 200;
/**
 * Canonical BFF task statuses that belong in the tray's recent-failures list.
 * The UI treats `normalizeRecordedStatus(...) === 'terminal-failure'` as a
 * failure, so the BFF status filter must cover every status in that set.
 */
export const TASK_TRAY_FAILURE_STATUSES = ['Failed', 'Rejected', 'Conflict', 'Stale'] as const;

function isActiveStatus(status: string | null | undefined): boolean {
	const normalized = normalizeTaskStatus(status ?? undefined);
	return (
		normalized === 'queued' ||
		normalized === 'pending' ||
		normalized === 'accepted' ||
		normalized === 'running' ||
		normalized === 'awaiting-operator-input'
	);
}

function isFailedStatus(status: string | null | undefined): boolean {
	return (
		normalizeTaskStatus(status ?? undefined) === 'failed' ||
		normalizeRecordedStatus(status) === 'terminal-failure'
	);
}

function isTerminalPhase(phase: string): boolean {
	return (
		phase === 'terminal-success' ||
		phase === 'terminal-failure' ||
		phase === 'terminal-cancelled'
	);
}

function statusForTerminalPhase(phase: string): string {
	if (phase === 'terminal-success') return 'Succeeded';
	if (phase === 'terminal-cancelled') return 'Cancelled';
	return 'Failed';
}

function timestamp(value: unknown): number | null {
	return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function fromListRow(row: TaskListItem): TaskTrayItem | null {
	if (!row || typeof row.task_id !== 'string' || !row.task_id.trim()) return null;
	const resourceName =
		typeof row.resource_name === 'string' && row.resource_name.trim()
			? row.resource_name
			: undefined;
	return {
		task_id: row.task_id.trim(),
		status: typeof row.status === 'string' ? row.status : 'unknown',
		operation: typeof row.operation === 'string' ? row.operation : '',
		resource_kind: typeof row.resource_kind === 'string' ? row.resource_kind : '',
		resource_id: typeof row.resource_id === 'string' ? row.resource_id : '',
		...(resourceName ? { resource_name: resourceName } : {}),
		actor: typeof row.actor === 'string' ? row.actor : '',
		started_unix_ms: timestamp(row.started_unix_ms),
		finished_unix_ms: timestamp(row.finished_unix_ms),
		error_code: sanitizeDiagnosticText(row.error_code),
		error_message: sanitizeDiagnosticText(row.error_message)
	};
}

function fromOutcome(outcome: TaskTrayOutcomeLike): TaskTrayItem | null {
	const taskId = outcome.operationId?.trim();
	if (!taskId) return null;
	const terminal = isTerminalPhase(outcome.phase);
	const status = terminal
		? outcome.recordedStatus || statusForTerminalPhase(outcome.phase)
		: outcome.recordedStatus || 'Accepted';
	const resourceName =
		outcome.targetLabel && outcome.targetLabel !== outcome.targetId
			? outcome.targetLabel
			: undefined;
	return {
		task_id: taskId,
		status,
		operation: outcome.action || '',
		resource_kind: outcome.targetKind ?? '',
		resource_id: outcome.targetId ?? '',
		...(resourceName ? { resource_name: resourceName } : {}),
		started_unix_ms: outcome.createdAt,
		finished_unix_ms: terminal ? outcome.updatedAt : null,
		error_code: sanitizeDiagnosticText(outcome.errorCode),
		error_message: sanitizeDiagnosticText(outcome.errorMessage)
	};
}

function nonNegativeCount(value: unknown): number {
	return typeof value === 'number' && Number.isFinite(value) && value > 0
		? Math.floor(value)
		: 0;
}

export function buildTaskTrayView(
	fetched: TaskListItem[],
	outcomes: TaskTrayOutcomeLike[],
	serverTotals?: TaskTrayServerTotals
): TaskTrayView {
	const merged = new Map<string, TaskTrayItem>();
	const fetchedActiveIds = new Set<string>();

	for (const row of fetched) {
		const item = fromListRow(row);
		if (!item) continue;
		merged.set(item.task_id, item);
		if (isActiveStatus(item.status)) fetchedActiveIds.add(item.task_id);
	}

	const terminalOutcomeIds = new Set<string>();
	for (const outcome of outcomes) {
		const taskId = outcome.operationId?.trim();
		if (!taskId) continue;
		if (isTerminalPhase(outcome.phase)) terminalOutcomeIds.add(taskId);

		const existing = merged.get(taskId);
		const fromOutcomeItem = fromOutcome(outcome);

		if (isTerminalPhase(outcome.phase)) {
			if (fromOutcomeItem) {
				merged.set(taskId, {
					...(existing ?? fromOutcomeItem),
					status: fromOutcomeItem.status,
					operation: existing?.operation || fromOutcomeItem.operation,
					resource_kind: existing?.resource_kind || fromOutcomeItem.resource_kind,
					resource_id: existing?.resource_id || fromOutcomeItem.resource_id,
					resource_name: existing?.resource_name ?? fromOutcomeItem.resource_name,
					started_unix_ms: existing?.started_unix_ms ?? fromOutcomeItem.started_unix_ms,
					finished_unix_ms: existing?.finished_unix_ms ?? fromOutcomeItem.finished_unix_ms,
					error_code: fromOutcomeItem.error_code ?? existing?.error_code ?? null,
					error_message: fromOutcomeItem.error_message ?? existing?.error_message ?? null
				});
			}
			continue;
		}

		if (outcome.phase !== 'accepted-running' && outcome.phase !== 'refresh-unknown') continue;

		// A confirmed terminal list row is not downgraded by an older in-session
		// accepted outcome.
		if (existing && !isActiveStatus(existing.status) && !isFailedStatus(existing.status)) {
			continue;
		}
		if (!existing && fromOutcomeItem) {
			merged.set(taskId, fromOutcomeItem);
			continue;
		}
		if (existing && fromOutcomeItem) {
			merged.set(taskId, {
				...existing,
				status: existing.status || fromOutcomeItem.status,
				operation: existing.operation || fromOutcomeItem.operation,
				resource_kind: existing.resource_kind || fromOutcomeItem.resource_kind,
				resource_id: existing.resource_id || fromOutcomeItem.resource_id,
				resource_name: existing.resource_name ?? fromOutcomeItem.resource_name,
				started_unix_ms: existing.started_unix_ms ?? fromOutcomeItem.started_unix_ms
			});
		}
	}

	const all = Array.from(merged.values());
	const active = all
		.filter((item) => isActiveStatus(item.status) && !terminalOutcomeIds.has(item.task_id))
		.sort((a, b) => (b.started_unix_ms ?? 0) - (a.started_unix_ms ?? 0));
	const recentFailures = all
		.filter((item) => isFailedStatus(item.status))
		.sort(
			(a, b) =>
				(b.finished_unix_ms ?? b.started_unix_ms ?? 0) -
				(a.finished_unix_ms ?? a.started_unix_ms ?? 0)
		);

	let suppressedFetchedActive = 0;
	for (const taskId of fetchedActiveIds) {
		if (terminalOutcomeIds.has(taskId)) suppressedFetchedActive += 1;
	}

	const serverActiveCount = nonNegativeCount(serverTotals?.activeCount);
	const serverFailureCount = nonNegativeCount(serverTotals?.failureCount);
	const activeCount = Math.max(
		active.length,
		Math.max(0, serverActiveCount - suppressedFetchedActive)
	);
	const failureCount = Math.max(recentFailures.length, serverFailureCount);

	return {
		active: active.slice(0, MAX_TRAY_ACTIVE),
		recentFailures: recentFailures.slice(0, MAX_TRAY_FAILURES),
		activeCount,
		failureCount
	};
}

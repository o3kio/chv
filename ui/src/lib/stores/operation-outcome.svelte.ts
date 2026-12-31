/**
 * Bounded presentation state for accepted/terminal operation outcomes (#1121).
 *
 * Accepted requests, terminal task results and refresh/ambiguity failures are
 * deliberately separate phases. Module-level state survives client-side route
 * changes, so a task terminal event can still confirm (or fail) an operation
 * started on another page.
 */
import { toast, type ToastAction } from './toast.svelte';
import { registerSessionResetListener } from './session-reset.ts';
import { getTask } from '#lib/bff/tasks.ts';
import type { TaskListItem } from '#lib/bff/types.ts';
import {
	formatAcceptedMessage,
	formatAcceptedWithoutReferenceMessage,
	formatAmbiguousMessage,
	formatRefreshFailureMessage,
	formatTerminalMessage,
	inferTargetId,
	inferTargetKind,
	isTerminalOutcomeState,
	normalizeRecordedStatus,
	operationLink,
	type NormalizedMutationResponse,
	type NormalizedRecordedState,
	type OperationContext,
	type OperationReference
} from '#lib/webui/operation-outcome.ts';

export type OperationPhase =
	| 'submitting'
	| 'accepted-running'
	| 'terminal-success'
	| 'terminal-failure'
	| 'terminal-cancelled'
	| 'refresh-unknown'
	| 'ambiguous'
	| 'rejected';

export interface OperationOutcomeEntry {
	/** Internal key (never shown as an operation id). */
	key: string;
	/** Real BFF operation/task id, or null when no reference exists. */
	operationId: string | null;
	phase: OperationPhase;
	action: string;
	actionLabel?: string;
	targetKind?: string;
	targetId?: string;
	targetLabel?: string;
	message: string;
	recordedStatus?: string | null;
	errorCode?: string | null;
	errorMessage?: string | null;
	refreshError?: string | null;
	/** Scope of the refresh that failed, used to avoid over-broad recovery. */
	refreshScope?: RefreshScope | null;
	/** Phase/message to restore once a failed state refresh recovers. */
	previousPhase?: OperationPhase | null;
	previousMessage?: string | null;
	nextRefreshPath?: string | null;
	retriedAfter?: string | null;
	createdAt: number;
	updatedAt: number;
}

export interface TerminalTaskLike {
	task_id: string;
	status: string;
	summary?: string;
	operation?: string;
	resource_kind?: string;
	resource_id?: string;
	error_code?: string | null;
	error_message?: string | null;
	finished_unix_ms?: number | null;
	event_unix_ms?: number | null;
}

export interface RefreshScope {
	patterns?: string[];
	sidebar?: boolean;
	detailId?: string;
}

const MAX_ENTRIES = 100;
const MAX_TERMINAL_DEDUP = 1000;

function isTerminalPhase(phase: OperationPhase): boolean {
	return (
		phase === 'terminal-success' ||
		phase === 'terminal-failure' ||
		phase === 'terminal-cancelled'
	);
}

function terminalStateForPhase(phase: OperationPhase): NormalizedRecordedState {
	if (phase === 'terminal-success') return 'terminal-success';
	if (phase === 'terminal-cancelled') return 'terminal-cancelled';
	return 'terminal-failure';
}

function mergeTerminalRecordedStatus(
	incoming: string | null | undefined,
	existing: string | null | undefined
): string | null {
	if (incoming && isTerminalOutcomeState(normalizeRecordedStatus(incoming))) {
		return incoming;
	}
	return existing ?? null;
}

function normalizeRefreshScope(scope?: RefreshScope | null): RefreshScope | null {
	if (!scope) return null;
	const patterns =
		Array.isArray(scope.patterns) && scope.patterns.length > 0
			? Array.from(
					new Set(scope.patterns.filter((p) => typeof p === 'string' && p.length > 0))
				).sort()
			: undefined;
	return {
		...(patterns ? { patterns } : {}),
		sidebar: scope.sidebar === true,
		...(scope.detailId ? { detailId: scope.detailId } : {})
	};
}

function refreshScopeCovers(success: RefreshScope | null, failure: RefreshScope | null): boolean {
	// Legacy/unscoped failures carry no narrower scope to compare against;
	// production callers always record a scope. A scoped failure is only
	// cleared by a successful refresh whose scope covers it.
	if (!failure) return true;
	if (!success) return false;
	if (failure.sidebar && !success.sidebar) return false;
	const failurePatterns = failure.patterns ?? [];
	if (failurePatterns.length > 0) {
		const successPatterns = success.patterns ?? [];
		if (!failurePatterns.every((pattern) => successPatterns.includes(pattern))) {
			return false;
		}
	}
	if (failure.detailId && success.detailId !== failure.detailId) return false;
	return true;
}

function recoverablePreviousPhase(
	phase: OperationPhase | null | undefined
): OperationPhase | null {
	if (phase === 'accepted-running' || phase === 'ambiguous') return phase;
	return null;
}

function actionFromContext(ctx: Partial<OperationContext>, fallback?: string | null): string {
	return ctx.action || fallback || 'Request';
}

function targetContext(
	ctx: Partial<OperationContext>,
	raw?: unknown
): Pick<OperationContext, 'targetKind' | 'targetId' | 'targetLabel'> {
	const targetId = ctx.targetId ?? inferTargetId(raw) ?? undefined;
	const targetKind = ctx.targetKind ?? inferTargetKind(raw);
	return {
		targetKind,
		targetId,
		targetLabel: ctx.targetLabel
	};
}

function toastActionFor(operationId: string): ToastAction {
	const link = operationLink(operationId);
	return {
		label: link.label,
		href: link.href,
		ariaLabel: `View task ${operationId}`
	};
}

function reconcileActionFor(ctx: Partial<OperationContext>): ToastAction | undefined {
	const query = ctx.targetId || ctx.targetLabel;
	if (!query) return undefined;
	return {
		label: 'Inspect tasks',
		href: `/tasks?query=${encodeURIComponent(query)}`,
		ariaLabel: `Inspect tasks for ${query} before retrying`
	};
}

export class OperationOutcomeStore {
	entries = $state<OperationOutcomeEntry[]>([]);
	private requestSeq = 0;
	private sessionEpoch = 0;
	private terminalNotified = new Set<string>();
	private terminalOrder: string[] = [];

	private put(entry: OperationOutcomeEntry): void {
		const idx = this.entries.findIndex((e) => e.key === entry.key);
		if (idx >= 0) {
			this.entries = this.entries.map((e, i) => (i === idx ? entry : e));
			return;
		}
		this.entries = [entry, ...this.entries].slice(0, MAX_ENTRIES);
	}

	private update(key: string, patch: Partial<OperationOutcomeEntry>): OperationOutcomeEntry | undefined {
		const existing = this.entries.find((e) => e.key === key);
		if (!existing) return undefined;
		const updated = { ...existing, ...patch, updatedAt: Date.now() };
		this.put(updated);
		return updated;
	}

	begin(context: Partial<OperationContext> = {}): string {
		const key = `request:${++this.requestSeq}`;
		const now = Date.now();
		const target = targetContext(context);
		const merged: OperationContext = {
			action: actionFromContext(context),
			actionLabel: context.actionLabel,
			...target
		};
		const label = merged.actionLabel || merged.action;
		const targetLabel = merged.targetLabel || merged.targetId || merged.targetKind || 'target';
		this.put({
			key,
			operationId: null,
			phase: 'submitting',
			action: merged.action,
			actionLabel: merged.actionLabel,
			...target,
			message: `Submitting ${label} for ${targetLabel}…`,
			createdAt: now,
			updatedAt: now
		});
		return key;
	}

	/** Increments whenever session-scoped state is cleared (logout/401/403/account switch). */
	get epoch(): number {
		return this.sessionEpoch;
	}

	byKey(key: string | null | undefined): OperationOutcomeEntry | undefined {
		if (!key) return undefined;
		return this.entries.find((e) => e.key === key);
	}

	byOperationId(operationId: string | null | undefined): OperationOutcomeEntry | undefined {
		if (!operationId) return undefined;
		return this.entries.find((e) => e.operationId === operationId);
	}

	markRejected(
		key: string,
		context: Partial<OperationContext>,
		detail: {
			message?: string;
			errorCode?: string | null;
			errorMessage?: string | null;
			summary?: string | null;
			operationId?: string | null;
			nextRefreshPath?: string | null;
			retriedAfter?: string | null;
		} = {}
	): OperationOutcomeEntry | undefined {
		const target = targetContext(context);
		const existing = this.byKey(key);
		const patch: Partial<OperationOutcomeEntry> = {
			phase: 'rejected',
			...target,
			operationId: detail.operationId ?? existing?.operationId ?? null,
			errorCode: detail.errorCode ?? null,
			errorMessage: detail.errorMessage ?? detail.message ?? null,
			nextRefreshPath: detail.nextRefreshPath ?? existing?.nextRefreshPath ?? null,
			retriedAfter: detail.retriedAfter ?? existing?.retriedAfter ?? null,
			message:
				detail.message ||
				`Rejected ${context.actionLabel || context.action || 'request'} for ${
					target.targetLabel || target.targetId || 'target'
				}.`
		};
		return this.update(key, patch);
	}

	/**
	 * Record an accepted response carrying a real operation reference. Terminal
	 * `recorded_status` replay values are authoritative terminal evidence.
	 */
	recordAccepted(
		context: Partial<OperationContext>,
		normalized: NormalizedMutationResponse,
		raw?: unknown,
		requestKey?: string
	): OperationOutcomeEntry | undefined {
		if (requestKey) this.update(requestKey, { phase: 'accepted-running' });
		if (!normalized.operation) return undefined;
		const operation = normalized.operation;
		const target = targetContext(context, raw);
		const now = Date.now();
		const state = normalized.recordedState ?? 'accepted-running';

		if (isTerminalOutcomeState(state)) {
			return this.recordTerminalOutcome(
				operation,
				state,
				{
					action: actionFromContext(context, normalized.summary),
					actionLabel: context.actionLabel,
					...target
				},
				{
					recordedStatus: normalized.recordedStatus ?? operation.recordedStatus,
					errorCode: normalized.errorCode ?? operation.errorCode,
					errorMessage: normalized.errorMessage ?? operation.errorMessage,
					requestKey
				}
			);
		}

		// A terminal task event may beat the HTTP response. Never downgrade
		// authoritative terminal evidence back to accepted-running; enrich the
		// retained terminal entry with the request context and only clean up the
		// in-flight request placeholder.
		const existing = this.byOperationId(operation.operationId);
		if (existing && isTerminalPhase(existing.phase)) {
			const mergedContext: Partial<OperationContext> = {
				action: context.action || existing.action,
				actionLabel: context.actionLabel ?? existing.actionLabel,
				targetKind: context.targetKind ?? existing.targetKind,
				targetId: context.targetId ?? existing.targetId,
				targetLabel: context.targetLabel ?? existing.targetLabel
			};
			const recordedStatus = mergeTerminalRecordedStatus(
				normalized.recordedStatus ?? operation.recordedStatus,
				existing.recordedStatus
			);
			const errorCode =
				normalized.errorCode ?? operation.errorCode ?? existing.errorCode ?? null;
			const errorMessage =
				normalized.errorMessage ?? operation.errorMessage ?? existing.errorMessage ?? null;
			const nextRefreshPath = operation.refreshPath ?? existing.nextRefreshPath ?? null;
			const retriedAfter = operation.retriedAfter ?? existing.retriedAfter ?? null;
			const updated = this.update(existing.key, {
				action: mergedContext.action,
				actionLabel: mergedContext.actionLabel,
				targetKind: mergedContext.targetKind,
				targetId: mergedContext.targetId,
				targetLabel: mergedContext.targetLabel,
				recordedStatus,
				errorCode,
				errorMessage,
				nextRefreshPath,
				retriedAfter,
				message: formatTerminalMessage(mergedContext, operation.operationId, {
					state: terminalStateForPhase(existing.phase),
					recordedStatus,
					errorCode,
					errorMessage
				})
			});
			if (updated && updated.message !== existing.message) {
				this.notifyTerminal(existing.phase, updated.message, operation.operationId, existing.key);
			}
			if (requestKey) this.removeKey(requestKey);
			return updated ?? existing;
		}
		const message = formatAcceptedMessage(
			{
				action: actionFromContext(context, normalized.summary),
				actionLabel: context.actionLabel,
				...target,
				pendingNote: context.pendingNote
			},
			operation.operationId
		);
		const entry: OperationOutcomeEntry = {
			key: `op:${operation.operationId}`,
			operationId: operation.operationId,
			phase: 'accepted-running',
			action: actionFromContext(context, normalized.summary),
			actionLabel: context.actionLabel,
			...target,
			message,
			recordedStatus: normalized.recordedStatus ?? null,
			errorCode: normalized.errorCode ?? null,
			errorMessage: normalized.errorMessage ?? null,
			nextRefreshPath: operation.refreshPath ?? null,
			retriedAfter: operation.retriedAfter ?? null,
			createdAt: this.byOperationId(operation.operationId)?.createdAt ?? now,
			updatedAt: now
		};
		if (requestKey) this.removeKey(requestKey);
		this.put(entry);
		toast.info(message, {
			key: entry.key,
			action: toastActionFor(operation.operationId),
			duration: 10000
		});
		return entry;
	}

	recordAcceptedWithoutReference(
		context: Partial<OperationContext>,
		normalized: NormalizedMutationResponse,
		raw?: unknown,
		requestKey?: string
	): OperationOutcomeEntry | undefined {
		const target = targetContext(context, raw);
		const message = formatAcceptedWithoutReferenceMessage({
			action: actionFromContext(context, normalized.summary),
			actionLabel: context.actionLabel,
			...target
		});
		const now = Date.now();
		const key = requestKey ?? `request:${++this.requestSeq}`;
		const entry: OperationOutcomeEntry = {
			key,
			operationId: null,
			phase: 'ambiguous',
			action: actionFromContext(context, normalized.summary),
			actionLabel: context.actionLabel,
			...target,
			message,
			recordedStatus: normalized.recordedStatus ?? null,
			errorCode: normalized.errorCode ?? null,
			errorMessage: normalized.errorMessage ?? null,
			nextRefreshPath: normalized.nextRefreshPath ?? null,
			retriedAfter: normalized.retriedAfter ?? null,
			createdAt: now,
			updatedAt: now
		};
		this.put(entry);
		toast.error(message, {
			key,
			action: reconcileActionFor(target),
			duration: 12000
		});
		return entry;
	}

	recordAmbiguous(
		context: Partial<OperationContext>,
		reason: string,
		requestKey?: string,
		raw?: unknown,
		detail: {
			errorCode?: string | null;
			errorMessage?: string | null;
			recordedStatus?: string | null;
			nextRefreshPath?: string | null;
			retriedAfter?: string | null;
		} = {}
	): OperationOutcomeEntry {
		const key = requestKey ?? `request:${++this.requestSeq}`;
		const existing = this.byKey(key);
		const target = targetContext(context, raw);
		const merged: Partial<OperationContext> = {
			action: actionFromContext(context, existing?.action),
			actionLabel: context.actionLabel ?? existing?.actionLabel,
			targetKind: target.targetKind ?? existing?.targetKind,
			targetId: target.targetId ?? existing?.targetId,
			targetLabel: target.targetLabel ?? existing?.targetLabel
		};
		const errorCode = detail.errorCode ?? existing?.errorCode ?? null;
		const errorMessage = detail.errorMessage ?? existing?.errorMessage ?? reason;
		const recordedStatus = detail.recordedStatus ?? existing?.recordedStatus ?? null;
		const nextRefreshPath = detail.nextRefreshPath ?? existing?.nextRefreshPath ?? null;
		const retriedAfter = detail.retriedAfter ?? existing?.retriedAfter ?? null;
		const message = formatAmbiguousMessage(merged, errorMessage, errorCode);
		const now = Date.now();
		const entry: OperationOutcomeEntry = {
			...existing,
			key,
			operationId: existing?.operationId ?? null,
			phase: 'ambiguous',
			action: merged.action!,
			actionLabel: merged.actionLabel,
			targetKind: merged.targetKind,
			targetId: merged.targetId,
			targetLabel: merged.targetLabel,
			message,
			errorCode,
			errorMessage,
			recordedStatus,
			nextRefreshPath,
			retriedAfter,
			refreshError: existing?.refreshError ?? null,
			refreshScope: existing?.refreshScope ?? null,
			createdAt: existing?.createdAt ?? now,
			updatedAt: now
		};
		this.put(entry);
		toast.error(message, {
			key,
			action: reconcileActionFor(merged),
			duration: 12000
		});
		return entry;
	}

	recordRefreshUnknown(
		context: Partial<OperationContext>,
		operationId: string | null,
		reason: string,
		requestKey?: string,
		existingMessage?: string | null,
		refreshScope?: RefreshScope | null
	): OperationOutcomeEntry {
		const existing = operationId ? this.byOperationId(operationId) : this.byKey(requestKey);
		const effectiveContext: Partial<OperationContext> = existing
			? {
					action: existing.action,
					actionLabel: existing.actionLabel,
					targetKind: existing.targetKind,
					targetId: existing.targetId,
					targetLabel: existing.targetLabel
				}
			: context;
		const target = targetContext(effectiveContext);
		const effectiveOperationId = operationId ?? existing?.operationId ?? null;
		const message = formatRefreshFailureMessage(
			{
				action: actionFromContext(effectiveContext),
				actionLabel: effectiveContext.actionLabel,
				...target
			},
			effectiveOperationId,
			reason
		);
		const now = Date.now();
		const normalizedScope = normalizeRefreshScope(refreshScope) ?? existing?.refreshScope ?? null;
		// A confirmed terminal outcome must not be downgraded by a later
		// refresh failure. Keep the terminal phase and surface the stale-view
		// failure as a separate notification.
		if (existing && isTerminalPhase(existing.phase)) {
			const updated = this.update(existing.key, {
				refreshError: reason,
				refreshScope: normalizedScope
			});
			toast.error(message, {
				key: `${existing.key}:refresh`,
				action: effectiveOperationId
					? toastActionFor(effectiveOperationId)
					: reconcileActionFor(target),
				duration: undefined
			});
			return updated ?? existing;
		}
		const key =
			existing?.key ??
			(operationId ? `op:${operationId}` : (requestKey ?? `request:${++this.requestSeq}`));
		const previousPhase =
			existing?.phase === 'refresh-unknown'
				? recoverablePreviousPhase(existing.previousPhase)
				: recoverablePreviousPhase(existing?.phase);
		const previousMessage =
			existing?.phase === 'refresh-unknown'
				? (existing.previousMessage ?? null)
				: previousPhase
					? (existing?.message ?? null)
					: null;
		const entry: OperationOutcomeEntry = {
			...existing,
			key,
			operationId: effectiveOperationId,
			phase: 'refresh-unknown',
			action: actionFromContext(effectiveContext, existing?.action),
			actionLabel: effectiveContext.actionLabel ?? existing?.actionLabel,
			targetKind: target.targetKind ?? existing?.targetKind,
			targetId: target.targetId ?? existing?.targetId,
			targetLabel: target.targetLabel ?? existing?.targetLabel,
			message: existingMessage ? `${message} (${existingMessage})` : message,
			refreshError: reason,
			refreshScope: normalizedScope,
			previousPhase,
			previousMessage,
			recordedStatus: existing?.recordedStatus ?? null,
			errorCode: existing?.errorCode ?? null,
			errorMessage: existing?.errorMessage ?? null,
			nextRefreshPath: existing?.nextRefreshPath ?? null,
			retriedAfter: existing?.retriedAfter ?? null,
			createdAt: existing?.createdAt ?? now,
			updatedAt: now
		};
		this.put(entry);
		if (requestKey && requestKey !== key) this.removeKey(requestKey);
		toast.error(message, {
			key,
			action: effectiveOperationId
				? toastActionFor(effectiveOperationId)
				: reconcileActionFor(target),
			duration: undefined
		});
		return entry;
	}

	/**
	 * Resolve stale-view refresh failures once a state refresh covers the
	 * failed scope. A terminal outcome stays confirmed; refresh-unknown entries
	 * return to the accepted/ambiguous phase they had before the refresh
	 * failure, or are discarded when no confirmed outcome exists.
	 */
	recordRefreshSuccess(scope?: RefreshScope | null): void {
		const successScope = normalizeRefreshScope(scope);
		const now = Date.now();
		let changed = false;
		const next: OperationOutcomeEntry[] = [];
		for (const entry of this.entries) {
			const failureScope = entry.refreshScope
				? normalizeRefreshScope(entry.refreshScope)
				: null;
			if (
				!entry.refreshError ||
				!refreshScopeCovers(successScope, failureScope)
			) {
				next.push(entry);
				continue;
			}
			changed = true;
			toast.dismissByKey(`${entry.key}:refresh`);
			if (isTerminalPhase(entry.phase)) {
				next.push({
					...entry,
					refreshError: null,
					refreshScope: null,
					previousPhase: null,
					previousMessage: null,
					updatedAt: now
				});
				continue;
			}
			if (entry.phase === 'refresh-unknown') {
				toast.dismissByKey(entry.key);
				const previousPhase = recoverablePreviousPhase(entry.previousPhase);
				if (previousPhase) {
					const message =
						entry.previousMessage ??
						(previousPhase === 'accepted-running' && entry.operationId
							? formatAcceptedMessage(
									{
										action: entry.action,
										actionLabel: entry.actionLabel,
										targetKind: entry.targetKind,
										targetId: entry.targetId,
										targetLabel: entry.targetLabel
									},
									entry.operationId
								)
							: entry.message);
					next.push({
						...entry,
						phase: previousPhase,
						message,
						refreshError: null,
						refreshScope: null,
						previousPhase: null,
						previousMessage: null,
						updatedAt: now
					});
					continue;
				}
				if (entry.operationId) {
					next.push({
						...entry,
						phase: 'accepted-running',
						message: formatAcceptedMessage(
							{
								action: entry.action,
								actionLabel: entry.actionLabel,
								targetKind: entry.targetKind,
								targetId: entry.targetId,
								targetLabel: entry.targetLabel
							},
							entry.operationId
						),
						refreshError: null,
						refreshScope: null,
						previousPhase: null,
						previousMessage: null,
						updatedAt: now
					});
					continue;
				}
				// No confirmed prior outcome and no operation reference: drop the
				// transient refresh placeholder rather than leaving a dead end.
				continue;
			}
			next.push({
				...entry,
				refreshError: null,
				refreshScope: null,
				previousPhase: null,
				previousMessage: null,
				updatedAt: now
			});
		}
		if (changed) this.entries = next;
	}

	private clearRefreshError(key: string): OperationOutcomeEntry | undefined {
		const existing = this.byKey(key);
		if (!existing) return undefined;
		if (!existing.refreshError) return existing;
		toast.dismissByKey(`${key}:refresh`);
		if (existing.phase === 'refresh-unknown') toast.dismissByKey(key);
		return this.update(key, {
			refreshError: null,
			refreshScope: null,
			previousPhase: null,
			previousMessage: null
		});
	}

	private recordTerminalOutcome(
		operation: Pick<OperationReference, 'operationId' | 'recordedStatus' | 'refreshPath' | 'retriedAfter' | 'errorCode' | 'errorMessage'>,
		state: NormalizedRecordedState,
		context: Partial<OperationContext>,
		detail: {
			recordedStatus?: string | null;
			errorCode?: string | null;
			errorMessage?: string | null;
			requestKey?: string;
		} = {}
	): OperationOutcomeEntry {
		const operationId = operation.operationId;
		const dedupKey = operationId;
		const existing = this.byOperationId(operationId);
		const key = existing?.key ?? `op:${operationId}`;
		const existingTerminal = existing && isTerminalPhase(existing.phase) ? existing : undefined;
		const alreadyNotified = this.terminalNotified.has(dedupKey);
		if (!alreadyNotified) this.markTerminalNotified(dedupKey);

		const target = targetContext(context);
		const mergedContext: Partial<OperationContext> = {
			action: actionFromContext(context, existing?.action),
			actionLabel: context.actionLabel ?? existing?.actionLabel,
			targetKind: target.targetKind ?? existing?.targetKind,
			targetId: target.targetId ?? existing?.targetId,
			targetLabel: target.targetLabel ?? existing?.targetLabel
		};
		const recordedStatus = existingTerminal
			? mergeTerminalRecordedStatus(
					detail.recordedStatus ?? operation.recordedStatus,
					existingTerminal.recordedStatus
				)
			: (detail.recordedStatus ?? operation.recordedStatus ?? existing?.recordedStatus ?? null);
		const errorCode = detail.errorCode ?? operation.errorCode ?? existing?.errorCode ?? null;
		const errorMessage =
			detail.errorMessage ?? operation.errorMessage ?? existing?.errorMessage ?? null;
		const nextRefreshPath = operation.refreshPath ?? existing?.nextRefreshPath ?? null;
		const retriedAfter = operation.retriedAfter ?? existing?.retriedAfter ?? null;
		const phase: OperationPhase = existingTerminal
			? existingTerminal.phase
			: state === 'terminal-success'
				? 'terminal-success'
				: state === 'terminal-cancelled'
					? 'terminal-cancelled'
					: 'terminal-failure';
		const message = formatTerminalMessage(
			mergedContext,
			operationId,
			{
				state: terminalStateForPhase(phase),
				recordedStatus,
				errorCode,
				errorMessage
			}
		);
		const now = Date.now();
		const entry: OperationOutcomeEntry = {
			key,
			operationId,
			phase,
			action: mergedContext.action || existing?.action || 'Task',
			actionLabel: mergedContext.actionLabel,
			targetKind: mergedContext.targetKind,
			targetId: mergedContext.targetId,
			targetLabel: mergedContext.targetLabel,
			message,
			recordedStatus,
			errorCode,
			errorMessage,
			refreshError: existing?.refreshError ?? null,
			refreshScope: existing?.refreshError ? (existing.refreshScope ?? null) : null,
			previousPhase: null,
			previousMessage: null,
			nextRefreshPath,
			retriedAfter,
			createdAt: existing?.createdAt ?? now,
			updatedAt: now
		};
		if (detail.requestKey && detail.requestKey !== key) this.removeKey(detail.requestKey);
		this.put(entry);

		// A terminal notification is delivered once per operation id. Repeated
		// delivery still merges late detail (cause, status, target or label
		// enrichment); when the notification text changes, update the existing
		// keyed toast in place instead of adding a duplicate.
		if (!alreadyNotified) {
			this.notifyTerminal(phase, message, operationId, key);
		} else if (existingTerminal && message !== existing?.message) {
			this.notifyTerminal(phase, message, operationId, key);
		}
		return entry;
	}

	private notifyTerminal(
		phase: OperationPhase,
		message: string,
		operationId: string,
		key: string
	): void {
		const action = toastActionFor(operationId);
		if (phase === 'terminal-success') {
			toast.success(message, { key, action, duration: 10000 });
		} else if (phase === 'terminal-failure') {
			toast.error(message, { key, action, duration: undefined });
		} else {
			toast.info(message, { key, action, duration: 10000 });
		}
	}

	private markTerminalNotified(taskId: string): void {
		if (this.terminalNotified.has(taskId)) return;
		this.terminalNotified.add(taskId);
		this.terminalOrder.push(taskId);
		if (this.terminalOrder.length > MAX_TERMINAL_DEDUP) {
			const oldest = this.terminalOrder.shift();
			if (oldest) this.terminalNotified.delete(oldest);
		}
	}

	recordTerminalTask(task: TerminalTaskLike): OperationOutcomeEntry | null {
		const state = normalizeRecordedStatus(task.status);
		if (!isTerminalOutcomeState(state)) return null;
		const operationId = task.task_id?.trim();
		if (!operationId) return null;
		const existing = this.byOperationId(operationId);
		const context: Partial<OperationContext> = existing
			? {
					action: existing.action,
					actionLabel: existing.actionLabel,
					targetKind: existing.targetKind,
					targetId: existing.targetId,
					targetLabel: existing.targetLabel
				}
			: {
					action: task.summary || task.operation || 'Task',
					targetKind: task.resource_kind,
					targetId: task.resource_id,
					targetLabel: task.resource_id
				};
		if (!existing && this.terminalNotified.has(operationId)) return null;
		return this.recordTerminalOutcome(
			{ operationId, recordedStatus: task.status },
			state,
			context,
			{
				recordedStatus: task.status,
				errorCode: task.error_code ?? null,
				errorMessage: task.error_message ?? null
			}
		);
	}

	async reconcile(operationId: string, token?: string): Promise<OperationOutcomeEntry | null> {
		const epoch = this.sessionEpoch;
		const res = await getTask({ task_id: operationId }, token);
		// The session may have been cleared (logout, 401/403, account switch)
		// while the lookup was in flight. A late response must not repopulate or
		// overwrite the cleared outcome state or emit toasts.
		if (this.sessionEpoch !== epoch) return null;
		const detail = res?.detail as TaskListItem | undefined;
		if (!detail) return null;
		const terminal = this.recordTerminalTask({
			task_id: detail.task_id,
			status: detail.status,
			operation: detail.operation,
			resource_kind: detail.resource_kind,
			resource_id: detail.resource_id,
			error_code: detail.error_code,
			error_message: detail.error_message,
			finished_unix_ms: detail.finished_unix_ms
		});
		if (terminal) {
			return this.clearRefreshError(terminal.key) ?? terminal;
		}
		const existing = this.byOperationId(operationId);
		if (!existing) return null;
		if (isTerminalPhase(existing.phase)) return this.clearRefreshError(existing.key) ?? existing;
		const state = normalizeRecordedStatus(detail.status);
		const errorCode = detail.error_code ?? null;
		const errorMessage = detail.error_message ?? null;
		if (!isTerminalOutcomeState(state) && state !== 'accepted-running') {
			return (
				this.update(existing.key, {
					recordedStatus: detail.status,
					errorCode,
					errorMessage
				}) ?? existing
			);
		}
		const updated = this.update(existing.key, {
			phase: 'accepted-running',
			recordedStatus: detail.status,
			errorCode,
			errorMessage,
			previousPhase: null,
			previousMessage: null,
			message: formatAcceptedMessage(
				{
					action: existing.action,
					actionLabel: existing.actionLabel,
					targetKind: existing.targetKind,
					targetId: existing.targetId,
					targetLabel: existing.targetLabel
				},
				operationId
			)
		});
		return updated ?? existing;
	}

	private removeKey(key: string): void {
		if (!key) return;
		this.entries = this.entries.filter((e) => e.key !== key);
	}

	discard(key: string | null | undefined): void {
		if (!key) return;
		this.removeKey(key);
	}

	clear(): void {
		this.sessionEpoch += 1;
		this.entries = [];
		this.terminalNotified.clear();
		this.terminalOrder = [];
		// Keep requestSeq monotonic so a late continuation carrying an old
		// `request:N` key can never match or remove a new session placeholder.
	}
}

export const operationOutcomes = new OperationOutcomeStore();
registerSessionResetListener(() => operationOutcomes.clear());

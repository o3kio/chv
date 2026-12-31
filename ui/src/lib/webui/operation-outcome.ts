/**
 * Pure normalization/formatting helpers for accepted vs terminal operation
 * outcomes (ADR-046, issue #1121).
 *
 * The BFF has two historical operation-reference spellings: create returns
 * `operation_id`/`status` in the UI type (and `task_id` on the current route),
 * while mutations return `accepted`/`task_id`. The UI must normalize both into
 * a real operation reference without ever inventing an id.
 */

import { sanitizeDiagnosticText } from '#lib/webui/task-detail.ts';

export interface OutcomeDisplaySource {
	message: string;
	errorCode?: string | null;
	errorMessage?: string | null;
	refreshError?: string | null;
}

/** Sanitize every diagnostic string rendered by an operation outcome notice. */
export function sanitizeOutcomeDisplay(
	source: OutcomeDisplaySource,
	reconcileError: string
): {
	message: string;
	errorCode: string | null;
	errorMessage: string | null;
	refreshError: string | null;
	reconcileError: string | null;
} {
	return {
		message: sanitizeDiagnosticText(source.message) ?? source.message,
		errorCode: sanitizeDiagnosticText(source.errorCode),
		errorMessage: sanitizeDiagnosticText(source.errorMessage),
		refreshError: sanitizeDiagnosticText(source.refreshError),
		reconcileError: sanitizeDiagnosticText(reconcileError)
	};
}

export type OperationOutcomePhase =
	| 'submitting'
	| 'accepted-running'
	| 'terminal-success'
	| 'terminal-failure'
	| 'terminal-cancelled'
	| 'refresh-unknown'
	| 'ambiguous'
	| 'rejected';

export type NormalizedRecordedState =
	| 'accepted-running'
	| 'terminal-success'
	| 'terminal-failure'
	| 'terminal-cancelled'
	| 'unknown';

export interface OperationContext {
	/** BFF operation type, e.g. `CreateVm`, `DeleteVm`, `StartVm`. */
	action: string;
	/** Human label, e.g. `Create instance`, `Delete instance`. */
	actionLabel?: string;
	targetKind?: string;
	targetId?: string;
	targetLabel?: string;
	/** Extra truthful copy for non-terminal accepted responses. */
	pendingNote?: string;
	/** Whether a task/operation reference is required by the contract. */
	expectOperationReference?: boolean;
	/** Legacy accepted responses whose contract explicitly has `task_id: null`. */
	allowMissingOperationReference?: boolean;
}

export interface OperationReference {
	operationId: string;
	recordedStatus?: string | null;
	refreshPath?: string | null;
	retriedAfter?: string | null;
	errorCode?: string | null;
	errorMessage?: string | null;
}

export type ResponseDisposition =
	| 'synchronous'
	| 'operation'
	| 'accepted-without-reference'
	| 'rejected'
	| 'missing-operation-reference';

export interface NormalizedMutationResponse {
	disposition: ResponseDisposition;
	accepted?: boolean;
	operation?: OperationReference;
	recordedState?: NormalizedRecordedState;
	recordedStatus?: string | null;
	errorCode?: string | null;
	errorMessage?: string | null;
	nextRefreshPath?: string | null;
	retriedAfter?: string | null;
	summary?: string | null;
}

function isRecord(value: unknown): value is Record<string, unknown> {
	return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function hasOwn(obj: Record<string, unknown>, key: string): boolean {
	return Object.prototype.hasOwnProperty.call(obj, key);
}

function readNonEmptyString(obj: Record<string, unknown>, key: string): string | null {
	const value = obj[key];
	if (typeof value !== 'string') return null;
	const trimmed = value.trim();
	return trimmed.length > 0 ? trimmed : null;
}

function readNullableString(obj: Record<string, unknown>, key: string): string | null {
	const value = obj[key];
	if (value === null || value === undefined) return null;
	return readNonEmptyString(obj, key);
}

export function normalizeRecordedStatus(status: unknown): NormalizedRecordedState {
	if (typeof status !== 'string') return 'unknown';
	switch (status.trim().toLowerCase()) {
		case 'succeeded':
		case 'success':
		case 'completed':
			return 'terminal-success';
		case 'failed':
		case 'error':
		case 'rejected':
		case 'conflict':
		case 'stale':
		case 'superseded':
			return 'terminal-failure';
		case 'cancelled':
		case 'canceled':
			return 'terminal-cancelled';
		case 'accepted':
		case 'pending':
		case 'queued':
		case 'running':
		case 'in_progress':
		case 'in-progress':
		case 'retrypending':
		case 'retry_pending':
		case 'retry-pending':
		case 'awaitingoperatorinput':
		case 'awaiting_operator_input':
		case 'awaiting-operator-input':
			return 'accepted-running';
		default:
			return 'unknown';
	}
}

export function isTerminalOutcomeState(state: NormalizedRecordedState): boolean {
	return (
		state === 'terminal-success' ||
		state === 'terminal-failure' ||
		state === 'terminal-cancelled'
	);
}

export function isRecognizedOperationStatus(status: unknown): boolean {
	return normalizeRecordedStatus(status) !== 'unknown';
}

/**
 * Normalize a BFF mutation response into an explicit disposition. Never
 * fabricates an operation id; a response that promises an operation but omits
 * the reference is classified as `missing-operation-reference`.
 */
export function normalizeMutationResponse(
	raw: unknown,
	context?: Partial<OperationContext>
): NormalizedMutationResponse {
	if (!isRecord(raw)) return { disposition: 'synchronous' };

	const hasAcceptedKey = typeof raw.accepted === 'boolean';
	const explicitAccepted = hasAcceptedKey ? (raw.accepted as boolean) : undefined;
	const taskId = readNonEmptyString(raw, 'task_id');
	const operationId = readNonEmptyString(raw, 'operation_id');
	const id = taskId ?? operationId;
	const summary = readNonEmptyString(raw, 'summary') ?? readNonEmptyString(raw, 'message');
	const errorCode =
		readNullableString(raw, 'error_code') ?? readNullableString(raw, 'code') ?? null;
	const errorMessage =
		readNullableString(raw, 'error_message') ??
		(explicitAccepted === false ? readNonEmptyString(raw, 'message') : null) ??
		null;
	const nextRefreshPath = readNonEmptyString(raw, 'next_refresh_path');
	const retriedAfter = readNonEmptyString(raw, 'retried_after');

	const hasRecordedStatus = hasOwn(raw, 'recorded_status');
	let recordedStatus = readNonEmptyString(raw, 'recorded_status');
	if (!recordedStatus && id && isRecognizedOperationStatus(raw.status)) {
		recordedStatus = readNonEmptyString(raw, 'status');
	}

	const hasIdReferenceKey =
		hasOwn(raw, 'task_id') ||
		hasOwn(raw, 'operation_id') ||
		hasRecordedStatus ||
		(id !== null && isRecognizedOperationStatus(raw.status));
	const operationMarkers = hasIdReferenceKey || hasAcceptedKey;

	if (!operationMarkers && context?.expectOperationReference !== true) {
		return { disposition: 'synchronous' };
	}

	if (explicitAccepted === false) {
		return {
			disposition: 'rejected',
			accepted: false,
			operation: id
				? {
						operationId: id,
						recordedStatus,
						refreshPath: nextRefreshPath,
						retriedAfter,
						errorCode,
						errorMessage
					}
				: undefined,
			recordedStatus,
			errorCode,
			errorMessage,
			nextRefreshPath,
			retriedAfter,
			summary
		};
	}

	if (id) {
		const recordedState = recordedStatus
			? normalizeRecordedStatus(recordedStatus)
			: 'accepted-running';
		return {
			disposition: 'operation',
			accepted: true,
			operation: {
				operationId: id,
				recordedStatus,
				refreshPath: nextRefreshPath,
				retriedAfter,
				errorCode,
				errorMessage
			},
			recordedState: recordedState === 'unknown' ? 'accepted-running' : recordedState,
			recordedStatus,
			errorCode,
			errorMessage,
			nextRefreshPath,
			retriedAfter,
			summary
		};
	}

	// No id was returned. A response that claims acceptance or carries an
	// operation status promised an operation reference unless the caller
	// explicitly allows a legacy contract with no task id (for example the
	// network handlers that return `task_id: null` by contract).
	const allowMissing = context?.allowMissingOperationReference === true;
	const claimedOperation =
		explicitAccepted === true ||
		hasRecordedStatus ||
		(readNonEmptyString(raw, 'status') !== null && isRecognizedOperationStatus(raw.status));
	const promisedReference =
		(!allowMissing && context?.expectOperationReference === true) ||
		(!allowMissing && claimedOperation) ||
		(hasOwn(raw, 'task_id') && raw.task_id !== null) ||
		(hasOwn(raw, 'operation_id') && raw.operation_id !== null);

	if (promisedReference) {
		return {
			disposition: 'missing-operation-reference',
			accepted: explicitAccepted ?? true,
			recordedStatus,
			errorCode,
			errorMessage,
			nextRefreshPath,
			retriedAfter,
			summary
		};
	}

	if (explicitAccepted === true || readNonEmptyString(raw, 'status')) {
		return {
			disposition: 'accepted-without-reference',
			accepted: true,
			recordedStatus,
			errorCode,
			errorMessage,
			nextRefreshPath,
			retriedAfter,
			summary
		};
	}

	return { disposition: 'synchronous' };
}

export function inferTargetId(raw: unknown): string | null {
	if (!isRecord(raw)) return null;
	for (const key of [
		'vm_id',
		'volume_id',
		'network_id',
		'snapshot_id',
		'image_id',
		'node_id',
		'job_id',
		'resource_id',
		'target_id'
	]) {
		const value = readNonEmptyString(raw, key);
		if (value) return value;
	}
	return null;
}

/** Infer target kind from the response id field when the caller omitted it. */
export function inferTargetKind(raw: unknown): string | undefined {
	if (!isRecord(raw)) return undefined;
	if (readNonEmptyString(raw, 'vm_id')) return 'vm';
	if (readNonEmptyString(raw, 'volume_id')) return 'volume';
	if (readNonEmptyString(raw, 'network_id')) return 'network';
	if (readNonEmptyString(raw, 'snapshot_id')) return 'snapshot';
	if (readNonEmptyString(raw, 'image_id')) return 'image';
	if (readNonEmptyString(raw, 'node_id')) return 'node';
	if (readNonEmptyString(raw, 'job_id')) return 'job';
	if (readNonEmptyString(raw, 'resource_kind')) return readNonEmptyString(raw, 'resource_kind') ?? undefined;
	return undefined;
}

export function operationTypeMatches(contextAction: string, taskOperation: string): boolean {
	const expected = contextAction.trim().toLowerCase();
	const actual = taskOperation.trim().toLowerCase();
	if (!expected || !actual) return false;
	if (expected === actual) return true;
	const aliases: Record<string, string[]> = {
		deletevm: ['deletevm'],
		createvm: ['createvm'],
		startvm: ['startvm'],
		pausevm: ['pausevm'],
		resumevm: ['resumevm'],
		stopvm: ['stopvm', 'forcestopvm'],
		forcestopvm: ['forcestopvm', 'stopvm'],
		rebootvm: ['rebootvm', 'restartvm'],
		restartvm: ['restartvm', 'rebootvm'],
		migratevm: ['migratevm'],
		updatevmmetadata: ['updatevmmetadata', 'updatevm'],
		updatevm: ['updatevm', 'updatevmmetadata']
	};
	return (aliases[expected] ?? []).includes(actual) || (aliases[actual] ?? []).includes(expected);
}

export function describeTarget(ctx: Partial<OperationContext>): string {
	return ctx.targetLabel || ctx.targetId || ctx.targetKind || 'target';
}

export function describeAction(ctx: Partial<OperationContext>): string {
	return ctx.actionLabel || ctx.action || 'Request';
}

export function operationLink(operationId: string): { href: string; label: string } {
	return {
		href: `/tasks/${encodeURIComponent(operationId)}`,
		label: 'View task'
	};
}

export function formatAcceptedMessage(
	ctx: Partial<OperationContext>,
	operationId: string,
	extra?: { pendingNote?: string }
): string {
	const label = describeAction(ctx);
	const target = describeTarget(ctx);
	const note = extra?.pendingNote ?? ctx.pendingNote;
	const base = `${label} accepted for ${target} — task ${operationId} is pending.`;
	return note ? `${base} ${note}` : base;
}

export function formatTerminalMessage(
	ctx: Partial<OperationContext>,
	operationId: string,
	options: {
		state: NormalizedRecordedState;
		recordedStatus?: string | null;
		errorCode?: string | null;
		errorMessage?: string | null;
	}
): string {
	const label = describeAction(ctx);
	const target = describeTarget(ctx);
	const rawStatus = options.recordedStatus?.trim();
	const statusSuffix =
		rawStatus &&
		!['succeeded', 'success', 'completed', 'failed', 'error', 'cancelled', 'canceled'].includes(
			rawStatus.toLowerCase()
		)
			? ` (recorded status: ${rawStatus})`
			: '';

	if (options.state === 'terminal-success') {
		return `Completed: ${label} for ${target} — task ${operationId}${statusSuffix}.`;
	}
	const causeParts: string[] = [];
	if (options.errorCode) causeParts.push(`[${options.errorCode}]`);
	if (options.errorMessage) causeParts.push(options.errorMessage);
	const cause = causeParts.length > 0 ? ` ${causeParts.join(' ')}` : '';
	if (options.state === 'terminal-cancelled') {
		return `Cancelled: ${label} for ${target} — task ${operationId}${statusSuffix}.${cause}`;
	}
	return `Failed: ${label} for ${target} — task ${operationId}${statusSuffix}.${cause}`;
}

export function formatRefreshFailureMessage(
	ctx: Partial<OperationContext>,
	operationId: string | null,
	errorMessage: string
): string {
	const target = describeTarget(ctx);
	const ref = operationId ? `task ${operationId}` : 'the request';
	return `State refresh failed after ${ref} for ${target}: ${errorMessage}. Displayed data may be stale, so reconcile before retrying.`;
}

export function formatAmbiguousMessage(
	ctx: Partial<OperationContext>,
	errorMessage: string,
	errorCode?: string | null
): string {
	const label = describeAction(ctx);
	const target = describeTarget(ctx);
	const parts: string[] = [];
	if (errorCode) parts.push(`[${errorCode}]`);
	if (errorMessage) parts.push(errorMessage);
	const detail = parts.join(' ') || 'outcome could not be confirmed';
	return `Request outcome unknown for ${label} (${target}): ${detail}. No success or failure is confirmed, so reconcile before retrying.`;
}

export function formatAcceptedWithoutReferenceMessage(
	ctx: Partial<OperationContext>
): string {
	const label = describeAction(ctx);
	const target = describeTarget(ctx);
	// Do not echo the server summary here: legacy handlers can say
	// "deleted" even though this response carries no terminal confirmation.
	return `${label} accepted for ${target}, but no task reference was returned. Check the current state before retrying.`;
}

export function formatRejectedMessage(
	ctx: Partial<OperationContext>,
	options: { errorCode?: string | null; errorMessage?: string | null; summary?: string | null }
): string {
	const label = describeAction(ctx);
	const target = describeTarget(ctx);
	const parts: string[] = [];
	if (options.errorCode) parts.push(`[${options.errorCode}]`);
	if (options.errorMessage) parts.push(options.errorMessage);
	else if (options.summary) parts.push(options.summary);
	const detail = parts.length > 0 ? ` ${parts.join(' ')}` : '';
	return `Rejected: ${label} for ${target}.${detail}`;
}

export const ONLINE_RESIZE_PARTIAL_ERROR_CODE = 'RESIZE_STORAGE_GROWN_DEVICE_PENDING';
export const ONLINE_RESIZE_PARTIAL_ERROR_MESSAGE =
	'Online resize backing storage is grown and the device resize is pending.';
export const ONLINE_RESIZE_PARTIAL_LABEL = 'Partial — device resize pending';

/**
 * Keep the journaled partial-resize cause truthful even when the generic
 * diagnostic sanitizer collapses the server's semicolon-joined sentence.
 */
export function partialOnlineResizeErrorMessage(
	errorCode?: string | null,
	errorMessage?: string | null
): string | null {
	const message = (errorMessage ?? '').trim();
	if ((errorCode ?? '').trim() !== ONLINE_RESIZE_PARTIAL_ERROR_CODE) {
		return message || null;
	}
	if (!message || message === '[redacted environment dump]') {
		return ONLINE_RESIZE_PARTIAL_ERROR_MESSAGE;
	}
	return message;
}
export const ONLINE_RESIZE_PARTIAL_GUIDANCE =
	'Backing storage has grown, but the guest device resize is still pending; the guest does not yet see the new capacity. Do not treat this as success or start another resize: wait for this same task to reconcile, then verify the guest disk and filesystem before retrying.';
export const RETRY_PENDING_LABEL = 'Retry pending';
export const RETRY_PENDING_GUIDANCE =
	'The operation is waiting to retry and is not complete. Wait for this same task to reconcile; do not start a duplicate operation.';

export function isRetryPendingStatus(status?: string | null): boolean {
	const normalized = (status ?? '').trim().toLowerCase().replace(/[-_]/g, '');
	return normalized === 'retrypending';
}

/**
 * Online volume resize can report a partial outcome where host storage grew
 * but the guest device resize is still pending. Treat it as an explicit
 * partial/not-success state, never as terminal success.
 */
export function isPartialOnlineResizeOutcome(
	recordedStatus?: string | null,
	errorCode?: string | null,
	action?: string | null
): boolean {
	if ((errorCode ?? '').trim() === ONLINE_RESIZE_PARTIAL_ERROR_CODE) return true;
	return isRetryPendingStatus(recordedStatus) && /resize/i.test(action ?? '');
}

/**
 * Safe next-step guidance for an operation outcome. Pending or ambiguous
 * operations must not be blindly retried; rejected requests created nothing.
 */
export function operationRetryGuidance(phase: string): string {
	switch (phase) {
		case 'submitting':
			return 'Submitting the request. Wait for the control plane response before retrying.';
		case 'accepted-running':
			return 'The request is accepted but not complete. Wait for a terminal result before retrying, and inspect the task if it does not finish.';
		case 'terminal-failure':
			return 'The operation failed. Review the recorded cause and target, check task history and current inventory, and confirm no duplicate resource exists before retrying.';
		case 'terminal-cancelled':
			return 'The operation was cancelled. Verify the current state before submitting a new request.';
		case 'refresh-unknown':
			return 'The request was accepted or completed, but displayed state is stale. Reconcile the operation or retry the state refresh before retrying the create.';
		case 'ambiguous':
			return 'The outcome is unknown, and a request may already have been accepted. Check task history and current inventory before retrying.';
		case 'rejected':
			return 'The control plane rejected the request and no operation was accepted. Correct the reported problem before submitting again.';
		default:
			return '';
	}
}

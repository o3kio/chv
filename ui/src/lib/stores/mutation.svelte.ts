import { liveState, type InvalidateOpts } from './live-state.svelte';
import { toast } from './toast.svelte';
import { operationOutcomes, type OperationOutcomeEntry } from './operation-outcome.svelte';
import {
	formatAmbiguousMessage,
	formatTerminalMessage,
	inferTargetId,
	inferTargetKind,
	normalizeMutationResponse,
	type NormalizedMutationResponse,
	type OperationContext,
	type ResponseDisposition
} from '#lib/webui/operation-outcome.ts';

export interface MutateOpts<T = unknown> {
	patterns?: string[];
	sidebar?: boolean;
	detailId?: string;
	delayMs?: number;
	successMessage?: string | ((result: T) => string);
	errorMessage?: string;
	skipRefresh?: boolean;
	/** Action/target context retained across accepted, ambiguous and terminal states. */
	operation?: Partial<OperationContext>;
	expectOperationReference?: boolean;
	allowMissingOperationReference?: boolean;
	/**
	 * Skip operation-outcome normalization for run-based mutation contracts
	 * (for example architecture apply/destroy) whose result tracks lifecycle
	 * via a run id and may legitimately carry `task_id: null`. The result is
	 * handled like a synchronous mutation: refresh state and return it.
	 */
	skipOperationNormalization?: boolean;
	/** Reject with a refresh-unknown outcome so callers retain form/navigation context. */
	throwOnRefreshFailure?: boolean;
	/**
	 * Post-success hook invoked with the mutation result only after the
	 * mutation succeeds (or is accepted with an operation reference) and,
	 * unless `skipRefresh` is set, after the post-mutation refresh completes.
	 * With `skipRefresh: true` the hook runs immediately after success without
	 * refreshing. It is never called for rejected, terminal-failure,
	 * terminal-cancelled, ambiguous, stale-session, or refresh-failure
	 * outcomes, including when the caller-requested refresh failed.
	 *
	 * Any error thrown by `onSuccess` propagates out of `mutateWithRefresh`
	 * unchanged after the mutation and refresh have already succeeded. It is
	 * treated as a caller hook failure, not as a mutation outcome, and does
	 * not emit an additional error toast.
	 */
	onSuccess?: (result: T) => void | Promise<void>;
}

export type MutationOutcomePhase =
	| 'ambiguous'
	| 'rejected'
	| 'terminal-failure'
	| 'terminal-cancelled'
	| 'refresh-unknown';

export class MutationOutcomeError extends Error {
	readonly outcomePhase: MutationOutcomePhase;
	readonly outcomeKey?: string;
	readonly operationId?: string | null;
	readonly code?: string | null;
	readonly context?: Partial<OperationContext>;

	constructor(
		message: string,
		details: {
			phase: MutationOutcomePhase;
			outcomeKey?: string;
			operationId?: string | null;
			code?: string | null;
			context?: Partial<OperationContext>;
		}
	) {
		super(message);
		this.name = 'MutationOutcomeError';
		this.outcomePhase = details.phase;
		this.outcomeKey = details.outcomeKey;
		this.operationId = details.operationId ?? null;
		this.code = details.code ?? null;
		this.context = details.context;
	}
}

export function isMutationOutcomeError(err: unknown): err is MutationOutcomeError {
	return err instanceof MutationOutcomeError;
}

function getErrorMessage(err: unknown): string {
	if (err instanceof Error) return err.message;
	if (typeof err === 'string') return err;
	return 'Task failed';
}

function errorCodeOf(err: unknown): string | null {
	if (err && typeof err === 'object' && 'code' in err) {
		const code = (err as { code?: unknown }).code;
		if (typeof code === 'string' && code.trim()) return code;
	}
	return null;
}

function statusOf(err: unknown): number | null {
	if (err && typeof err === 'object' && 'status' in err) {
		const status = (err as { status?: unknown }).status;
		if (typeof status === 'number') return status;
	}
	return null;
}

function isAmbiguousTransportError(err: unknown): boolean {
	const code = errorCodeOf(err);
	if (code === 'TIMEOUT' || code === 'NETWORK_ERROR') return true;
	const status = statusOf(err);
	if (status === 0) return true;
	if (err instanceof Error) {
		if (err.name === 'AbortError' || err.name === 'TimeoutError') return true;
		if (/timed?\s*out|network error|failed to fetch|fetch failed|unable to connect to the server/i.test(err.message)) return true;
	}
	return false;
}

function mergeContext(
	base: Partial<OperationContext>,
	raw: unknown
): Partial<OperationContext> {
	const targetId = base.targetId ?? inferTargetId(raw) ?? undefined;
	const targetKind = base.targetKind ?? inferTargetKind(raw);
	return {
		...base,
		targetId,
		targetKind
	};
}

function errorMessageFrom(err: unknown, fallback: string): string {
	if (err instanceof Error && err.message) return err.message;
	if (typeof err === 'string' && err.trim()) return err;
	return fallback;
}

interface RefreshResult {
	refreshed: boolean;
	entry: OperationOutcomeEntry | null;
	/** The session was cleared while the refresh was in flight. */
	stale: boolean;
}

function refreshUnknownError(
	entry: OperationOutcomeEntry | null,
	context: Partial<OperationContext>,
	operationId: string | null
): MutationOutcomeError {
	return new MutationOutcomeError(
		entry?.message ||
			'Request was accepted or completed, but state refresh failed. Displayed data may be stale, so reconcile before retrying.',
		{
			phase: 'refresh-unknown',
			outcomeKey: entry?.key,
			operationId: entry?.operationId ?? operationId,
			code: entry?.errorCode ?? null,
			context
		}
	);
}

async function refreshAfterMutation<T>(
	opts: MutateOpts<T>,
	context: Partial<OperationContext>,
	operationId: string | null,
	requestKey: string,
	existingMessage: string | null | undefined,
	sessionEpoch: number
): Promise<RefreshResult> {
	const refreshOpts: InvalidateOpts = {
		patterns: opts.patterns,
		sidebar: opts.sidebar ?? true,
		detailId: opts.detailId,
		delayMs: opts.delayMs
	};
	const refreshScope = {
		patterns: refreshOpts.patterns,
		sidebar: refreshOpts.sidebar,
		detailId: refreshOpts.detailId
	};
	if (opts.delayMs && opts.delayMs > 0 && opts.operation) {
		refreshOpts.onDeferredRefreshError = (err) => {
			if (operationOutcomes.epoch !== sessionEpoch) return;
			operationOutcomes.recordRefreshUnknown(
				context,
				operationId,
				errorMessageFrom(err, 'Refresh failed'),
				requestKey,
				existingMessage,
				refreshScope
			);
		};
	}
	try {
		await liveState.invalidateAndRefresh(refreshOpts);
		if (operationOutcomes.epoch !== sessionEpoch) {
			return { refreshed: false, entry: null, stale: true };
		}
		operationOutcomes.recordRefreshSuccess(refreshScope);
		return { refreshed: true, entry: null, stale: false };
	} catch (refreshErr) {
		if (operationOutcomes.epoch !== sessionEpoch) {
			return { refreshed: false, entry: null, stale: true };
		}
		const entry = operationOutcomes.recordRefreshUnknown(
			context,
			operationId,
			errorMessageFrom(refreshErr, 'Refresh failed'),
			requestKey,
			existingMessage,
			refreshScope
		);
		return { refreshed: false, entry, stale: false };
	}
}

export async function mutateWithRefresh<T>(
	mutator: () => Promise<T>,
	opts: MutateOpts<T> = {}
): Promise<T> {
	const baseContext: Partial<OperationContext> = opts.operation ?? {};
	const sessionEpoch = operationOutcomes.epoch;
	const requestKey = operationOutcomes.begin(baseContext);
	const isStale = () => operationOutcomes.epoch !== sessionEpoch;

	let result: T;
	try {
		result = await mutator();
	} catch (err: unknown) {
		if (isAmbiguousTransportError(err)) {
			const reason = getErrorMessage(err);
			const context = mergeContext(baseContext, undefined);
			if (isStale()) {
				throw new MutationOutcomeError(
					formatAmbiguousMessage(context, reason, errorCodeOf(err)),
					{
						phase: 'ambiguous',
						outcomeKey: requestKey,
						code: errorCodeOf(err),
						context
					}
				);
			}
			const entry = operationOutcomes.recordAmbiguous(context, reason, requestKey, undefined, {
				errorCode: errorCodeOf(err),
				errorMessage: reason
			});
			throw new MutationOutcomeError(entry.message, {
				phase: 'ambiguous',
				outcomeKey: entry.key,
				code: entry.errorCode,
				context
			});
		}
		// A late rejection after logout/401/403/account switch must not recreate
		// the cleared outcome entry or raise a stale toast.
		if (isStale()) throw err;
		const msg = opts.errorMessage || getErrorMessage(err);
		operationOutcomes.markRejected(requestKey, baseContext, {
			message: msg,
			errorCode: errorCodeOf(err),
			errorMessage: getErrorMessage(err)
		});
		toast.error(msg);
		throw err;
	}

	const context = mergeContext(baseContext, result);
	const normalized: NormalizedMutationResponse = opts.skipOperationNormalization
		? { disposition: 'synchronous' }
		: normalizeMutationResponse(result, {
				...context,
				expectOperationReference:
					opts.expectOperationReference ?? context.expectOperationReference,
				allowMissingOperationReference:
					opts.allowMissingOperationReference ?? context.allowMissingOperationReference
			});
	const disposition: ResponseDisposition = normalized.disposition;

	if (disposition === 'rejected') {
		const message =
			normalized.errorMessage ||
			normalized.summary ||
			opts.errorMessage ||
			'Request was rejected';
		const rejectedOperationId = normalized.operation?.operationId ?? null;
		if (!isStale()) {
			operationOutcomes.markRejected(requestKey, context, {
				message,
				errorCode: normalized.errorCode,
				errorMessage: normalized.errorMessage,
				summary: normalized.summary,
				operationId: rejectedOperationId,
				nextRefreshPath: normalized.operation?.refreshPath ?? null,
				retriedAfter: normalized.operation?.retriedAfter ?? null
			});
			toast.error(message);
		}
		throw new MutationOutcomeError(message, {
			phase: 'rejected',
			outcomeKey: requestKey,
			operationId: rejectedOperationId,
			code: normalized.errorCode,
			context
		});
	}

	if (disposition === 'missing-operation-reference') {
		const reason =
			normalized.errorMessage ||
			'Accepted response did not include a task_id or operation_id';
		if (isStale()) {
			throw new MutationOutcomeError(reason, {
				phase: 'ambiguous',
				outcomeKey: requestKey,
				code: normalized.errorCode,
				context
			});
		}
		const entry = operationOutcomes.recordAmbiguous(context, reason, requestKey, result, {
			errorCode: normalized.errorCode,
			errorMessage: normalized.errorMessage,
			recordedStatus: normalized.recordedStatus,
			nextRefreshPath: normalized.nextRefreshPath ?? normalized.operation?.refreshPath ?? null,
			retriedAfter: normalized.retriedAfter ?? normalized.operation?.retriedAfter ?? null
		});
		throw new MutationOutcomeError(entry.message, {
			phase: 'ambiguous',
			outcomeKey: entry.key,
			code: entry.errorCode,
			context
		});
	}

	if (disposition === 'accepted-without-reference') {
		if (isStale()) {
			throw new MutationOutcomeError(
				normalized.errorMessage ||
					'Request was accepted, but no task reference was returned. Check the current state before retrying.',
				{
					phase: 'ambiguous',
					outcomeKey: requestKey,
					code: normalized.errorCode,
					context
				}
			);
		}
		const entry = operationOutcomes.recordAcceptedWithoutReference(
			context,
			normalized,
			result,
			requestKey
		);
		if (!opts.skipRefresh) {
			const refresh = await refreshAfterMutation(
				opts,
				context,
				null,
				entry?.key ?? requestKey,
				undefined,
				sessionEpoch
			);
			if (refresh.stale || isStale()) {
				throw new MutationOutcomeError(
					entry?.message ||
						normalized.errorMessage ||
						'Request was accepted, but no task reference was returned. Check the current state before retrying.',
					{
						phase: 'ambiguous',
						outcomeKey: entry?.key ?? requestKey,
						operationId: null,
						code: normalized.errorCode ?? entry?.errorCode ?? null,
						context
					}
				);
			}
			if (!refresh.refreshed && opts.throwOnRefreshFailure) {
				throw refreshUnknownError(refresh.entry, context, null);
			}
		}
		// An accepted response without a real operation reference is ambiguous,
		// not a confirmed success: callers must keep their form/dialog context
		// and surface the outcome instead of running success callbacks.
		const currentEntry = operationOutcomes.byKey(entry?.key ?? requestKey) ?? entry;
		const phase = currentEntry?.phase === 'refresh-unknown' ? 'refresh-unknown' : 'ambiguous';
		throw new MutationOutcomeError(
			currentEntry?.message ||
				normalized.errorMessage ||
				'Request was accepted, but no task reference was returned. Check the current state before retrying.',
			{
				phase,
				outcomeKey: currentEntry?.key ?? entry?.key ?? requestKey,
				operationId: currentEntry?.operationId ?? null,
				code: normalized.errorCode ?? currentEntry?.errorCode ?? null,
				context
			}
		);
	}

	if (disposition === 'operation' && normalized.operation) {
		if (isStale()) {
			const recordedState = normalized.recordedState;
			if (recordedState === 'terminal-failure' || recordedState === 'terminal-cancelled') {
				throw new MutationOutcomeError(
					formatTerminalMessage(context, normalized.operation.operationId, {
						state: recordedState,
						recordedStatus: normalized.recordedStatus,
						errorCode: normalized.errorCode,
						errorMessage: normalized.errorMessage
					}),
					{
						phase: recordedState === 'terminal-cancelled' ? 'terminal-cancelled' : 'terminal-failure',
						outcomeKey: requestKey,
						operationId: normalized.operation.operationId,
						code: normalized.errorCode,
						context
					}
				);
			}
			return result;
		}
		const entry = operationOutcomes.recordAccepted(context, normalized, result, requestKey);

		if (entry?.phase === 'terminal-failure' || entry?.phase === 'terminal-cancelled') {
			throw new MutationOutcomeError(entry.message, {
				phase: entry.phase === 'terminal-cancelled' ? 'terminal-cancelled' : 'terminal-failure',
				outcomeKey: entry.key,
				operationId: entry.operationId,
				code: entry.errorCode,
				context
			});
		}

		if (!opts.skipRefresh) {
			const refresh = await refreshAfterMutation(
				opts,
				context,
				normalized.operation.operationId,
				requestKey,
				entry?.message,
				sessionEpoch
			);
			if (refresh.stale || isStale()) return result;
			if (!refresh.refreshed) {
				if (opts.throwOnRefreshFailure) {
					throw refreshUnknownError(refresh.entry, context, normalized.operation.operationId);
				}
				return result;
			}
		}
		if (opts.onSuccess) await opts.onSuccess(result);
		return result;
	}

	// A late synchronous result across an account/session clear must not write
	// outcomes or success toasts.
	if (isStale()) return result;

	// Synchronous mutation: only show the configured success copy once any
	// state refresh has succeeded, so refresh failures are never masked.
	if (!opts.skipRefresh) {
		const refresh = await refreshAfterMutation(
			opts,
			context,
			null,
			requestKey,
			undefined,
			sessionEpoch
		);
		if (refresh.stale || isStale()) return result;
		if (!refresh.refreshed) {
			if (opts.throwOnRefreshFailure) {
				throw refreshUnknownError(refresh.entry, context, null);
			}
			return result;
		}
	}

	if (isStale()) return result;
	operationOutcomes.discard(requestKey);
	if (opts.successMessage) {
		const message =
			typeof opts.successMessage === 'function'
				? opts.successMessage(result)
				: opts.successMessage;
		toast.success(message);
	}
	if (opts.onSuccess) await opts.onSuccess(result);
	return result;
}

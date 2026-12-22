/**
 * Detail-page refresh controller (day-2 operations A1).
 *
 * Polls the same `vms:detail:<id>` cache entry used by the route loader and
 * forces revalidation while a lifecycle action is pending or the desired and
 * observed power states disagree. Observed state stays authoritative: pending
 * actions clear only once the target observation arrives, the correlated task
 * reaches a terminal status, or a 60 s timeout surfaces a non-blocking notice.
 */
import { getStoredToken } from '#lib/api/client.ts';
import { getVm } from '#lib/bff/vms.ts';
import type { GetVmResponse } from '#lib/bff/types.ts';
import { cachedFetch, DETAIL_TTL } from '#lib/stores/api-cache.svelte.ts';
import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
import { FRESHNESS_POLICY } from '#lib/webui/freshness.ts';
import { buildDetailModel, type VmDetailModel } from '#lib/webui/vm-detail-model.ts';
import { actionPowerState } from '#lib/webui/vm-detail-power.ts';

export const DETAIL_TRANSITION_POLL_MS = 2_000;
export const DETAIL_IDLE_POLL_MS = FRESHNESS_POLICY.poll.inventoryMs;
export const DETAIL_PENDING_TIMEOUT_MS = 60_000;
export const DETAIL_TIMEOUT_NOTICE = 'State not yet observed; still refreshing';

const OBSERVED_TARGETS: Record<string, string> = {
	start: 'running',
	pause: 'paused',
	resume: 'running',
	shutdown: 'stopped',
	poweroff: 'stopped',
	restart: 'running'
};

interface PendingContext {
	action: string;
	target: string | null;
	baseline: string;
	sawTransition: boolean;
}

interface VmLifecycleExecutionResult {
	ok: boolean;
	taskId: string | null;
	outcomePhase: string | null;
}

export interface VmDetailRefreshOptions {
	getVmId: () => string;
	getCurrentTab: () => string;
	initialDetail: VmDetailModel;
	transitioningMs?: number;
	idleMs?: number;
	timeoutMs?: number;
	isTaskTerminal?: (taskId: string) => boolean;
	visibilityDocument?: Pick<Document, 'hidden' | 'addEventListener' | 'removeEventListener'> | null;
}

function normalizePower(value: string | null | undefined): string {
	return (value ?? '').trim().toLowerCase();
}

function observedState(detail: VmDetailModel): string {
	return normalizePower(actionPowerState(detail.summary));
}

function desiredObservedMismatch(detail: VmDetailModel): boolean {
	const desired = normalizePower(detail.summary.desired_power_state);
	if (!desired) return false;
	const observed = normalizePower(detail.summary.observed_power_state);
	return desired !== observed;
}

function isTerminalPhase(phase: string): boolean {
	return phase === 'terminal-success' || phase === 'terminal-failure' || phase === 'terminal-cancelled';
}

export class VmDetailRefreshController {
	detail = $state<VmDetailModel>(buildDetailModel(null, 'summary'));
	pendingAction = $state<string | null>(null);
	pendingTaskId = $state<string | null>(null);
	notice = $state<string | null>(null);

	private readonly options: VmDetailRefreshOptions;
	private readonly transitioningMs: number;
	private readonly idleMs: number;
	private readonly timeoutMs: number;
	private started = false;
	private destroyed = false;
	private activeVmId: string | null = null;
	private generation = 0;
	private actionSequence = 0;
	private pendingToken: number | null = null;
	private pollTimer: ReturnType<typeof setTimeout> | null = null;
	private pendingTimeoutTimer: ReturnType<typeof setTimeout> | null = null;
	private pendingTimeoutDeadline: number | null = null;
	private pendingTimeoutRemainingMs: number | null = null;
	private activePollGeneration: number | null = null;
	private pendingContext: PendingContext | null = null;
	private noticeContext: PendingContext | null = null;
	private noticeTaskId: string | null = null;
	private noticeToken: number | null = null;
	private visibilityAttached = false;

	constructor(options: VmDetailRefreshOptions) {
		this.options = options;
		this.transitioningMs = options.transitioningMs ?? DETAIL_TRANSITION_POLL_MS;
		this.idleMs = options.idleMs ?? DETAIL_IDLE_POLL_MS;
		this.timeoutMs = options.timeoutMs ?? DETAIL_PENDING_TIMEOUT_MS;
		this.detail = options.initialDetail;
	}

	get isTransitioning(): boolean {
		return this.pendingAction !== null || desiredObservedMismatch(this.detail);
	}

	get pollIntervalMs(): number {
		return this.isTransitioning ? this.transitioningMs : this.idleMs;
	}

	start(): void {
		if (this.started || this.destroyed) return;
		this.started = true;
		this.activeVmId = this.options.getVmId() || this.detail.summary.vm_id || null;
		this.attachVisibilityListener();
		this.scheduleNextPoll();
	}

	destroy(): void {
		this.destroyed = true;
		this.started = false;
		this.generation += 1;
		this.pendingToken = null;
		this.clearScheduledPoll();
		this.clearPendingTimeout();
		this.detachVisibilityListener();
	}

	/** Apply loader-owned detail while preserving last good data on refresh errors. */
	syncIncomingDetail(incoming: VmDetailModel, vmId?: string): void {
		const nextVmId = vmId || incoming.summary.vm_id || this.options.getVmId() || null;
		if (this.activeVmId !== null && nextVmId !== null && nextVmId !== this.activeVmId) {
			this.switchVm(nextVmId, incoming);
			return;
		}
		if (this.activeVmId === null) this.activeVmId = nextVmId;
		if (
			incoming.state === 'error' &&
			incoming.errorKind === 'transient' &&
			this.detail.state === 'ready'
		) {
			// Keep the last known good model visible for transient refresh failures
			// while still adopting route tab changes.
			if (incoming.currentTab !== this.detail.currentTab) {
				this.detail = { ...this.detail, currentTab: incoming.currentTab };
			}
			this.scheduleNextPoll();
			return;
		}
		this.detail = incoming;
		this.updatePendingFromObservation();
		this.scheduleNextPoll();
	}

	beginAction(action: string): boolean {
		if (this.destroyed || this.pendingAction) return false;
		this.clearNotice();
		this.pendingToken = ++this.actionSequence;
		this.pendingAction = action;
		this.pendingTaskId = null;
		this.pendingContext = {
			action,
			target: OBSERVED_TARGETS[action] ?? null,
			baseline: observedState(this.detail),
			sawTransition: false
		};
		this.clearPendingTimeout();
		if (this.isDocumentHidden()) {
			this.pendingTimeoutRemainingMs = this.timeoutMs;
		} else {
			this.armPendingTimeout(this.timeoutMs);
		}
		this.scheduleNextPoll();
		return true;
	}

	/** Non-lifecycle work (delete/migrate) keeps its existing clear-on-return behavior. */
	beginTransientAction(action: string): boolean {
		if (this.destroyed || this.pendingAction) return false;
		this.clearNotice();
		this.pendingToken = ++this.actionSequence;
		this.pendingAction = action;
		this.pendingTaskId = null;
		this.pendingContext = null;
		this.clearPendingTimeout();
		this.scheduleNextPoll();
		return true;
	}

	correlateTask(taskId: string | null | undefined): void {
		if (!this.pendingAction) {
			this.reconcilePending();
			return;
		}
		const trimmed = typeof taskId === 'string' ? taskId.trim() : '';
		if (trimmed) this.pendingTaskId = trimmed;
		this.reconcilePending();
	}

	/** Check the correlated task outcome recorded by the central task stream. */
	reconcilePending(): void {
		if (this.pendingAction && this.pendingTaskId && this.isTaskTerminal(this.pendingTaskId)) {
			this.finishPending(null);
			return;
		}
		if (
			!this.pendingAction &&
			this.notice &&
			this.noticeTaskId &&
			this.isTaskTerminal(this.noticeTaskId)
		) {
			this.clearNotice();
		}
	}

	clearPendingAction(): void {
		if (!this.pendingAction && !this.pendingTaskId) return;
		this.finishPending(null);
	}

	async runPendingAction(
		action: string,
		execute: () => Promise<VmLifecycleExecutionResult>
	): Promise<boolean> {
		if (!this.beginAction(action)) return false;
		const token = this.pendingToken;
		const generation = this.generation;
		let result: VmLifecycleExecutionResult;
		try {
			result = await execute();
		} catch (err) {
			if (this.isCurrentAction(token, generation)) this.clearPendingAction();
			throw err;
		}
		if (!this.isCurrentAction(token, generation)) {
			this.correlateLateResult(token, generation, result);
			return result.ok;
		}
		if (result.ok) {
			this.correlateTask(result.taskId);
			return true;
		}
		if (result.outcomePhase === 'ambiguous' || result.outcomePhase === 'refresh-unknown') {
			this.correlateTask(result.taskId);
		} else {
			this.clearPendingAction();
		}
		return false;
	}

	async runTransientAction(action: string, execute: () => Promise<boolean>): Promise<boolean> {
		if (!this.beginTransientAction(action)) return false;
		const token = this.pendingToken;
		const generation = this.generation;
		try {
			return await execute();
		} finally {
			if (this.isCurrentAction(token, generation)) this.clearPendingAction();
		}
	}

	/** Force one poll of the detail cache entry; used by the timer and tests. */
	async refreshNow(): Promise<void> {
		if (!this.started || this.destroyed || this.isDocumentHidden()) return;
		const generation = this.generation;
		if (this.activePollGeneration === generation) return;
		const vmId = this.activeVmId ?? this.options.getVmId() ?? '';
		if (!vmId) return;

		this.clearScheduledPoll();
		this.reconcilePending();
		this.activePollGeneration = generation;
		try {
			const res = await this.fetchVm(vmId);
			if (this.destroyed || generation !== this.generation || vmId !== this.activeVmId) return;
			if (res?.summary) {
				const next = buildDetailModel(
					res.summary,
					this.options.getCurrentTab(),
					this.detail.consoleUrl
				);
				this.detail = next;
				this.updatePendingFromObservation();
			}
		} catch {
			// cachedFetch already retains cached data and marks the key stale; keep the
			// last rendered detail model intact rather than replacing it with an error.
		} finally {
			if (this.activePollGeneration === generation) this.activePollGeneration = null;
			if (!this.destroyed && generation === this.generation) {
				this.scheduleNextPoll();
			}
		}
	}

	private fetchVm(vmId: string): Promise<GetVmResponse> {
		const token = getStoredToken() ?? undefined;
		return cachedFetch(
			`vms:detail:${vmId}`,
			() => getVm({ vm_id: vmId }, token),
			DETAIL_TTL,
			{ force: true }
		);
	}

	private isTaskTerminal(taskId: string): boolean {
		if (this.options.isTaskTerminal) return this.options.isTaskTerminal(taskId);
		const entry = operationOutcomes.byOperationId(taskId);
		return Boolean(entry && isTerminalPhase(entry.phase));
	}

	private isCurrentAction(token: number | null, generation: number): boolean {
		return (
			!this.destroyed &&
			token !== null &&
			this.pendingToken === token &&
			this.generation === generation
		);
	}

	/**
	 * A timed-out action can still resolve after its pending state was replaced
	 * by the timeout notice. Retain its task id for the notice only when it
	 * still belongs to that same action/VM and no newer action has taken over.
	 */
	private correlateLateResult(
		token: number | null,
		generation: number,
		result: VmLifecycleExecutionResult
	): void {
		if (token === null || this.destroyed || generation !== this.generation) return;
		if (this.pendingAction) return;
		const retainable =
			result.ok ||
			result.outcomePhase === 'ambiguous' ||
			result.outcomePhase === 'refresh-unknown';
		if (!retainable) return;
		if (!this.notice || !this.noticeContext || this.noticeToken !== token) return;
		const trimmed = typeof result.taskId === 'string' ? result.taskId.trim() : '';
		if (trimmed && !this.noticeTaskId) this.noticeTaskId = trimmed;
		this.reconcilePending();
	}

	private switchVm(vmId: string, incoming: VmDetailModel): void {
		this.generation += 1;
		this.activeVmId = vmId;
		this.clearScheduledPoll();
		this.clearPendingTimeout();
		this.pendingToken = null;
		this.pendingAction = null;
		this.pendingTaskId = null;
		this.pendingContext = null;
		this.clearNotice();
		this.detail = incoming;
		this.scheduleNextPoll();
	}

	private updatePendingFromObservation(): void {
		const observed = observedState(this.detail);
		if (this.pendingContext) {
			if (this.pendingSatisfied(this.pendingContext, observed)) {
				this.finishPending(null);
				return;
			}
		}
		if (this.noticeContext) {
			if (this.pendingSatisfied(this.noticeContext, observed)) {
				this.clearNotice();
			}
		}
	}

	private clearNotice(): void {
		this.notice = null;
		this.noticeContext = null;
		this.noticeTaskId = null;
		this.noticeToken = null;
	}

	private pendingSatisfied(context: PendingContext, observed: string): boolean {
		if (!observed) return false;
		if (context.target) {
			if (observed === context.target) {
				return context.baseline !== context.target || context.sawTransition;
			}
			if (observed !== context.baseline) context.sawTransition = true;
			return false;
		}
		// Unknown actions without a target stay pending until an observed
		// transition, a terminal task, or the timeout; never clear unchanged data.
		return observed !== context.baseline;
	}

	private finishPending(notice: string | null): void {
		const context = this.pendingContext;
		const taskId = this.pendingTaskId;
		const token = this.pendingToken;
		this.clearPendingTimeout();
		this.pendingToken = null;
		this.pendingAction = null;
		this.pendingTaskId = null;
		this.pendingContext = null;
		if (notice) {
			this.notice = notice;
			this.noticeContext = context;
			this.noticeTaskId = taskId;
			this.noticeToken = token;
		} else {
			this.clearNotice();
		}
		this.scheduleNextPoll();
	}

	private handlePendingTimeout(): void {
		this.pendingTimeoutTimer = null;
		this.pendingTimeoutDeadline = null;
		this.pendingTimeoutRemainingMs = null;
		if (!this.pendingAction) return;
		this.finishPending(DETAIL_TIMEOUT_NOTICE);
	}

	private armPendingTimeout(delayMs: number): void {
		if (this.pendingTimeoutTimer !== null) clearTimeout(this.pendingTimeoutTimer);
		this.pendingTimeoutDeadline = Date.now() + delayMs;
		this.pendingTimeoutRemainingMs = null;
		this.pendingTimeoutTimer = setTimeout(() => this.handlePendingTimeout(), delayMs);
	}

	private pausePendingTimeout(): void {
		if (!this.pendingAction) return;
		if (this.pendingTimeoutTimer === null || this.pendingTimeoutDeadline === null) return;
		this.pendingTimeoutRemainingMs = Math.max(0, this.pendingTimeoutDeadline - Date.now());
		clearTimeout(this.pendingTimeoutTimer);
		this.pendingTimeoutTimer = null;
		this.pendingTimeoutDeadline = null;
	}

	private resumePendingTimeout(): void {
		if (!this.pendingAction || this.pendingTimeoutTimer !== null) return;
		const remaining = this.pendingTimeoutRemainingMs;
		if (remaining === null) return;
		this.armPendingTimeout(remaining);
	}

	private clearPendingTimeout(): void {
		if (this.pendingTimeoutTimer !== null) {
			clearTimeout(this.pendingTimeoutTimer);
			this.pendingTimeoutTimer = null;
		}
		this.pendingTimeoutDeadline = null;
		this.pendingTimeoutRemainingMs = null;
	}

	private scheduleNextPoll(): void {
		this.clearScheduledPoll();
		if (!this.started || this.destroyed || this.isDocumentHidden()) return;
		const generation = this.generation;
		this.pollTimer = setTimeout(() => {
			this.pollTimer = null;
			if (this.destroyed || generation !== this.generation) return;
			void this.refreshNow();
		}, this.pollIntervalMs);
	}

	private clearScheduledPoll(): void {
		if (this.pollTimer) {
			clearTimeout(this.pollTimer);
			this.pollTimer = null;
		}
	}

	private visibilityDocument():
		| Pick<Document, 'hidden' | 'addEventListener' | 'removeEventListener'>
		| null {
		if (this.options.visibilityDocument !== undefined) return this.options.visibilityDocument;
		return typeof document !== 'undefined' ? document : null;
	}

	private isDocumentHidden(): boolean {
		return this.visibilityDocument()?.hidden === true;
	}

	private attachVisibilityListener(): void {
		if (this.visibilityAttached) return;
		const doc = this.visibilityDocument();
		if (!doc) return;
		doc.addEventListener('visibilitychange', this.handleVisibilityChange);
		this.visibilityAttached = true;
	}

	private detachVisibilityListener(): void {
		if (!this.visibilityAttached) return;
		const doc = this.visibilityDocument();
		doc?.removeEventListener('visibilitychange', this.handleVisibilityChange);
		this.visibilityAttached = false;
	}

	private readonly handleVisibilityChange = (): void => {
		if (!this.started || this.destroyed) return;
		if (this.isDocumentHidden()) {
			this.clearScheduledPoll();
			this.pausePendingTimeout();
			return;
		}
		this.scheduleNextPoll();
		this.resumePendingTimeout();
	};
}

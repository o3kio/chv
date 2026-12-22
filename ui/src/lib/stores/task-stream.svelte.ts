import { browser } from '$app/env';
import { clearToken, isLoggedIn } from '#lib/api/client.ts';
import { FRESHNESS_POLICY } from '#lib/webui/freshness.ts';
import { TASK_RESOURCE_KINDS } from '#lib/webui/tasks-load.ts';
import {
	isTerminalOutcomeState,
	normalizeRecordedStatus
} from '#lib/webui/operation-outcome.ts';
import {
	isSessionTerminatingReset,
	registerSessionResetListener,
	type SessionResetOptions
} from './session-reset.ts';

export interface TaskUpdate {
	task_id: string;
	status: string;
	summary: string;
	resource_kind: string;
	resource_id: string;
	event_unix_ms?: number | null;
	finished_unix_ms?: number | null;
	started_unix_ms?: number | null;
	error_code?: string | null;
	error_message?: string | null;
}

export type TaskStreamTransport = 'none' | 'sse' | 'polling';

/**
 * Defence-in-depth poll cadence while the SSE stream is open: detects a
 * terminal transition that the SSE tick missed without downgrading the
 * reported transport from `sse`.
 */
const SSE_SAFETY_POLL_INTERVAL_MS = 30_000;
/** Server-relative completion window for the SSE safety poll. */
const SSE_SAFETY_TERMINAL_WINDOW = '60s';
// Defence-in-depth alongside SSE/fallback polling: page 1 alone can miss >50
// recent terminal rows in the 60s safety window even after server-side
// resource-kind scoping, so this poll must not be the sole delivery path.
// Reuse the task-list vocabulary: these are the four real operation resource
// kinds accepted by BFF task list filters; UI-only watch tokens such as
// `image` have no server filter.
const SUPPORTED_TASK_RESOURCE_KINDS: ReadonlySet<string> = new Set(TASK_RESOURCE_KINDS);
const MAX_DELIVERED_OCCURRENCES = 500;
const MAX_TRACKED_EVENT_TIMES = 500;

/** Trim/lowercase/dedupe watched resource kinds once, preserving order. */
function normalizeResourceKinds(kinds?: string[]): string[] {
	if (!kinds) return [];
	const seen = new Set<string>();
	const normalized: string[] = [];
	for (const rawKind of kinds) {
		const kind = rawKind.trim().toLowerCase();
		if (!kind || seen.has(kind)) continue;
		seen.add(kind);
		normalized.push(kind);
	}
	return normalized;
}

export class TaskStreamStore {
	private abortCtrl: AbortController | null = null;
	private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
	// Session-scoped bounded dedupe keyed by terminal occurrence
	// (`task_id` + fingerprint: status + occurrence timestamp + failure cause).
	// Applied uniformly to SSE, fallback polling, and safety polls. Each
	// occurrence is remembered independently, so a reused operation_id can
	// deliver A then B while a delayed/repeated A is still suppressed instead of
	// regressing. Bounded FIFO Set with oldest eviction; suppressed duplicates
	// do not refresh insertion order (only newly delivered occurrences are
	// added). Residual: same-second same-status same-error reuse still produces
	// the same occurrence key because server timestamps have 1s resolution.
	private deliveredOccurrences = new Set<string>();
	// Bounded per-task latest delivered numeric event timestamp used to drop
	// out-of-order stale occurrences that arrive before their own key was seen.
	private latestEventTimes = new Map<string, number>();
	private pollTimer: ReturnType<typeof setInterval> | null = null;
	private pollIntervalMs = FRESHNESS_POLICY.poll.taskFallbackMs;
	private safetyPollTimer: ReturnType<typeof setInterval> | null = null;
	// Incremented on session clear so an old SSE reader or in-flight polling
	// response can never deliver account data into a new session.
	private sessionGeneration = 0;
	private desiredConnection = false;
	private lastResourceKinds: string[] | undefined;
	/** Preserved connection status vocabulary (#660/#799 compatibility). */
	status = $state<'idle' | 'connecting' | 'open' | 'error'>('idle');
	/** Transport actually delivering task updates, kept separate from status. */
	transport = $state<TaskStreamTransport>('none');
	/** A 401 stopped all stream/poll activity until re-login. */
	authExpired = $state(false);
	lastSseOpenedAt = $state<number | null>(null);
	lastPollSuccessAt = $state<number | null>(null);
	lastPollFailureAt = $state<number | null>(null);
	pollError = $state<string | null>(null);
	onTaskCompleted: ((task: TaskUpdate) => void) | null = null;
	onAuthExpired: (() => void) | null = null;

	private reconnectDelay = 1000;
	private readonly initialReconnectDelay = 1000;
	private readonly maxReconnectDelay = 30000;

	private isCurrentSession(generation: number): boolean {
		return generation === this.sessionGeneration;
	}

	private occurrenceKey(taskId: string, fingerprint: string): string {
		return `${taskId}\u0000${fingerprint}`;
	}

	private rememberDeliveredOccurrence(key: string): void {
		this.deliveredOccurrences.add(key);
		while (this.deliveredOccurrences.size > MAX_DELIVERED_OCCURRENCES) {
			const oldest = this.deliveredOccurrences.values().next().value;
			if (oldest === undefined) break;
			this.deliveredOccurrences.delete(oldest);
		}
	}

	private rememberLatestEventTime(taskId: string, eventTime: number): void {
		this.latestEventTimes.delete(taskId);
		this.latestEventTimes.set(taskId, eventTime);
		while (this.latestEventTimes.size > MAX_TRACKED_EVENT_TIMES) {
			const oldest = this.latestEventTimes.keys().next().value;
			if (oldest === undefined) break;
			this.latestEventTimes.delete(oldest);
		}
	}

	private numericEventTime(item: TaskUpdate): number | null {
		const eventTime =
			item.event_unix_ms ?? item.finished_unix_ms ?? item.started_unix_ms;
		return typeof eventTime === 'number' && Number.isFinite(eventTime) ? eventTime : null;
	}

	private terminalFingerprint(item: TaskUpdate): string {
		// Never fall back to Date.now(): missing timestamps must stay stable
		// across repeated deliveries of the same row. Include the cause so a
		// same-second reused operation_id with a different error is distinct.
		// Residual: server timestamps have 1s resolution, so the same
		// operation_id terminalizing to the same status with the same error
		// fields within the same second can still collide; a monotonic event
		// token would be required for a full guarantee.
		const eventTime =
			item.event_unix_ms ?? item.finished_unix_ms ?? item.started_unix_ms ?? '';
		const errorCode = item.error_code ?? '';
		const errorMessage = item.error_message ?? '';
		return `${item.status}\u0000${eventTime}\u0000${errorCode}\u0000${errorMessage}`;
	}

	private matchesWatchedScope(item: TaskUpdate): boolean {
		const watched = this.lastResourceKinds;
		if (!watched || watched.length === 0) return true;
		const itemKind = (item.resource_kind ?? '').trim().toLowerCase();
		if (!itemKind) return false;
		return watched.includes(itemKind);
	}

	private taskListRequestBody(safety: boolean): Record<string, unknown> {
		const filters: Record<string, string> = {};
		if (safety) filters.terminal_within = SSE_SAFETY_TERMINAL_WINDOW;
		// The list API filters only the four real operation resource kinds
		// (vm/node/volume/network). UI-only watch tokens such as `image` cannot
		// be server-filtered: if any watched kind is outside that set, omit both
		// kind filters and rely on client-side matchesWatchedScope over the
		// returned rows. If every watched kind is supported, narrow server-side.
		const watched = this.lastResourceKinds ?? [];
		const allWatchedSupported =
			watched.length > 0 &&
			watched.every((kind) => SUPPORTED_TASK_RESOURCE_KINDS.has(kind));
		if (allWatchedSupported) {
			if (watched.length === 1) {
				filters.resource_kind = watched[0];
			} else {
				filters.resource_kinds = watched.join(',');
			}
		}
		const body: Record<string, unknown> = {
			page: 1,
			page_size: 50,
			sort: { field: 'finished_unix_ms', direction: 'desc' }
		};
		if (Object.keys(filters).length > 0) body.filters = filters;
		return body;
	}

	private processTerminalItems(
		items: TaskUpdate[],
		source: 'SSE' | 'polling' | 'safety',
		generation = this.sessionGeneration
	): void {
		if (!this.isCurrentSession(generation)) return;
		for (const item of items) {
			if (!this.isCurrentSession(generation)) return;
			if (!this.matchesWatchedScope(item)) continue;
			if (!isTerminalOutcomeState(normalizeRecordedStatus(item.status))) continue;
			const eventTime = this.numericEventTime(item);
			if (eventTime !== null) {
				const latest = this.latestEventTimes.get(item.task_id);
				if (latest !== undefined && eventTime < latest) continue;
			}
			const key = this.occurrenceKey(item.task_id, this.terminalFingerprint(item));
			if (this.deliveredOccurrences.has(key)) continue;
			this.rememberDeliveredOccurrence(key);
			if (eventTime !== null) this.rememberLatestEventTime(item.task_id, eventTime);
			try {
				this.onTaskCompleted?.(item);
			} catch (cbErr) {
				// TODO: integrate structured logger instead of console
				// eslint-disable-next-line no-console
				console.error(`[taskStream] onTaskCompleted handler threw (${source}):`, cbErr);
			}
		}
	}

	/** Clear local auth-expiry gating after a successful re-login. */
	clearAuthExpired(): void {
		this.authExpired = false;
	}

	/** Mark auth expiry locally without re-notifying the originator. */
	markAuthExpired(): void {
		const wasExpired = this.authExpired;
		this.authExpired = true;
		this.desiredConnection = false;
		this.status = 'error';
		this.transport = 'none';
		this.stopPollingFallback();
		this.stopSafetyPolling();
		if (this.reconnectTimer) {
			clearTimeout(this.reconnectTimer);
			this.reconnectTimer = null;
		}
		const ctrl = this.abortCtrl;
		this.abortCtrl = null;
		if (ctrl) ctrl.abort();
		if (!wasExpired) clearToken();
	}

	private noteAuthExpired(): void {
		this.markAuthExpired();
		this.onAuthExpired?.();
	}

	async pollOnce(): Promise<void> {
		await this.pollTaskList(false);
	}

	private async pollSafety(): Promise<void> {
		await this.pollTaskList(true);
	}

	private async pollTaskList(safety: boolean): Promise<void> {
		if (this.authExpired || !isLoggedIn()) return;
		const generation = this.sessionGeneration;
		try {
			const res = await fetch('/v1/tasks', {
				method: 'POST',
				credentials: 'include',
				headers: {
					'Content-Type': 'application/json'
				},
				body: JSON.stringify(this.taskListRequestBody(safety))
			});
			if (!this.isCurrentSession(generation)) return;
			if (this.authExpired) return;
			if (res.status === 401) {
				// Token invalid/expired — stop polling and surface auth expiry.
				this.noteAuthExpired();
				return;
			}
			if (!res.ok) {
				this.lastPollFailureAt = Date.now();
				this.pollError = `HTTP ${res.status}`;
				return;
			}
			const data = await res.json();
			if (!this.isCurrentSession(generation)) return;
			if (this.authExpired) return;
			const items: TaskUpdate[] = (data.items || []).map((item: any) => ({
				task_id: item.task_id,
				status: item.status,
				summary: item.summary ?? item.operation ?? '',
				resource_kind: item.resource_kind ?? '',
				resource_id: item.resource_id ?? '',
				event_unix_ms:
					item.event_unix_ms ??
					item.finished_unix_ms ??
					item.started_unix_ms ??
					undefined,
				error_code: item.error_code ?? null,
				error_message: item.error_message ?? null
			}));
			this.processTerminalItems(items, safety ? 'safety' : 'polling', generation);
			this.lastPollSuccessAt = Date.now();
			this.pollError = null;
		} catch (err) {
			if (!this.isCurrentSession(generation)) return;
			if (this.authExpired) return;
			this.lastPollFailureAt = Date.now();
			this.pollError = err instanceof Error ? err.message : 'Polling request failed';
			// TODO: integrate structured logger instead of console
			// eslint-disable-next-line no-console
			console.warn('[taskStream] polling fallback request failed:', err);
		}
	}

	startPollingFallback(intervalMs = FRESHNESS_POLICY.poll.taskFallbackMs) {
		if (this.authExpired) return;
		// The faster fallback poll owns the transport while active; never run
		// the slower SSE safety poll alongside it.
		this.stopSafetyPolling();
		// Idempotent for repeated failure/recovery calls with the same cadence.
		if (this.pollTimer && this.pollIntervalMs === intervalMs) {
			this.transport = 'polling';
			return;
		}
		this.stopPollingFallback();
		this.pollIntervalMs = intervalMs;
		this.transport = 'polling';
		const timerGeneration = this.sessionGeneration;
		this.pollTimer = setInterval(() => {
			if (!this.isCurrentSession(timerGeneration)) {
				this.stopPollingFallback();
				return;
			}
			void this.pollOnce();
		}, intervalMs);
	}

	stopPollingFallback() {
		if (this.pollTimer) {
			clearInterval(this.pollTimer);
			this.pollTimer = null;
		}
	}

	private startSafetyPolling() {
		if (this.authExpired || this.safetyPollTimer) return;
		const timerGeneration = this.sessionGeneration;
		this.safetyPollTimer = setInterval(() => {
			if (!this.isCurrentSession(timerGeneration)) {
				this.stopSafetyPolling();
				return;
			}
			if (this.authExpired) {
				this.stopSafetyPolling();
				return;
			}
			// Safety polls are terminal-only, server-window bounded, and
			// persistently deduped, so overlap with SSE delivery is harmless
			// and historical rows cannot replay indefinitely.
			void this.pollSafety();
		}, SSE_SAFETY_POLL_INTERVAL_MS);
	}

	private stopSafetyPolling() {
		if (this.safetyPollTimer) {
			clearInterval(this.safetyPollTimer);
			this.safetyPollTimer = null;
		}
	}

	private scheduleReconnect(
		resourceKinds?: string[],
		generation = this.sessionGeneration
	) {
		if (!this.isCurrentSession(generation)) return;
		if (this.reconnectTimer || this.authExpired) return;
		const delay = this.reconnectDelay;
		this.reconnectDelay = Math.min(this.reconnectDelay * 2, this.maxReconnectDelay);
		this.reconnectTimer = setTimeout(() => {
			this.reconnectTimer = null;
			if (!this.isCurrentSession(generation) || this.authExpired) return;
			void this.openStream(resourceKinds, generation);
		}, delay);
	}

	private async openStream(
		resourceKinds?: string[],
		generation = this.sessionGeneration
	) {
		if (!browser || this.authExpired || !this.isCurrentSession(generation)) return;
		if (!isLoggedIn()) {
			this.startPollingFallback();
			return;
		}

		// Keep any fallback poll running while we attempt to re-open the stream;
		// only a successful SSE open replaces it.
		const normalizedKinds = normalizeResourceKinds(resourceKinds);
		const url = new URL('/v1/tasks/stream', window.location.origin);
		if (normalizedKinds.length > 0) {
			url.searchParams.set('resource_kinds', normalizedKinds.join(','));
		}

		const abortCtrl = new AbortController();
		this.abortCtrl = abortCtrl;
		this.status = 'connecting';
		const isCurrentConnection = () =>
			this.isCurrentSession(generation) && this.abortCtrl === abortCtrl;

		try {
			const res = await fetch(url.toString(), {
				credentials: 'include',
				headers: {
					Accept: 'text/event-stream'
				},
				signal: abortCtrl.signal
			});
			if (!isCurrentConnection()) return;

			if (!res.ok) {
				if (res.status === 401) {
					this.noteAuthExpired();
					return;
				}
				throw new Error(`HTTP ${res.status}`);
			}

			if (!res.body) {
				throw new Error('No response body');
			}

			this.stopPollingFallback();
			this.status = 'open';
			this.transport = 'sse';
			this.lastSseOpenedAt = Date.now();
			this.reconnectDelay = this.initialReconnectDelay;
			this.startSafetyPolling();

			const reader = res.body.getReader();
			const decoder = new TextDecoder();
			let buffer = '';

			while (true) {
				const { done, value } = await reader.read();
				if (!isCurrentConnection()) return;
				if (done) break;

				buffer += decoder.decode(value, { stream: true });
				const lines = buffer.split('\n');
				buffer = lines.pop() ?? '';

				let dataLine = '';
				for (const line of lines) {
					if (line.startsWith('data:')) {
						dataLine = line.slice(5).trim();
					} else if (line === '' && dataLine) {
						// Parse JSON in its own scope so handler exceptions are not
						// silently swallowed by the malformed-message catch.
						let payload: { items?: TaskUpdate[] } | null = null;
						try {
							payload = JSON.parse(dataLine) as { items?: TaskUpdate[] };
						} catch (parseErr) {
							// TODO: integrate structured logger instead of console
							// eslint-disable-next-line no-console
							console.warn('[taskStream] dropping malformed SSE message:', parseErr);
						}
						if (payload) {
							if (!isCurrentConnection()) return;
							const items: TaskUpdate[] = payload.items ?? [];
							this.processTerminalItems(items, 'SSE', generation);
						}
						dataLine = '';
					}
				}
			}

			if (!isCurrentConnection()) return;
			// Stream ended normally — fall back to polling and reconnect.
			this.abortCtrl = null;
			this.status = 'idle';
			this.transport = 'none';
			this.startPollingFallback();
			this.scheduleReconnect(normalizedKinds, generation);
		} catch (err) {
			if (!isCurrentConnection()) return;
			if ((err as Error).name === 'AbortError') {
				return;
			}
			this.abortCtrl = null;
			this.status = 'error';
			this.transport = 'none';
			this.startPollingFallback();
			this.scheduleReconnect(normalizedKinds, generation);
		}
	}

	async connect(resourceKinds?: string[]) {
		if (!browser) return;
		// Avoid stacking a second stream when already connected/connecting.
		if (this.status === 'connecting' || this.status === 'open') return;
		this.desiredConnection = true;
		const normalizedKinds = normalizeResourceKinds(resourceKinds);
		this.lastResourceKinds = normalizedKinds.length > 0 ? normalizedKinds : undefined;
		this.teardownConnection();
		if (!isLoggedIn()) {
			this.startPollingFallback();
			return;
		}
		await this.openStream(normalizedKinds);
	}

	private teardownConnection() {
		// Reset reconnect backoff, but retain the bounded occurrence dedupe set
		// so SSE/poll/reconnect cannot deliver the same terminal event twice.
		this.reconnectDelay = this.initialReconnectDelay;
		this.stopPollingFallback();
		this.stopSafetyPolling();
		if (this.reconnectTimer) {
			clearTimeout(this.reconnectTimer);
			this.reconnectTimer = null;
		}
		const ctrl = this.abortCtrl;
		this.abortCtrl = null;
		if (ctrl) ctrl.abort();
		this.status = 'idle';
		this.transport = 'none';
	}

	disconnect() {
		this.desiredConnection = false;
		this.lastResourceKinds = undefined;
		// Invalidate any in-flight safety/fallback poll or SSE reader so a
		// response resolving after disconnect cannot deliver into this store.
		this.sessionGeneration += 1;
		this.teardownConnection();
	}

	/**
	 * Drop stream state when the authenticated session ends. Aborts the old
	 * reader, cancels polling/reconnect timers, clears dedupe state, and
	 * invalidates any in-flight poll or SSE event from that session. An
	 * ordinary per-action 403 reset keeps a mounted shell's stream alive by
	 * immediately reconnecting with the same filter.
	 */
	resetSession(options?: Pick<SessionResetOptions, 'sessionTerminated'>) {
		const terminating = isSessionTerminatingReset(options);
		const shouldRestart = !terminating && this.desiredConnection;
		const resourceKinds = this.lastResourceKinds
			? [...this.lastResourceKinds]
			: undefined;
		if (terminating) {
			this.desiredConnection = false;
			this.lastResourceKinds = undefined;
		}
		this.sessionGeneration += 1;
		this.teardownConnection();
		this.deliveredOccurrences.clear();
		this.latestEventTimes.clear();
		if (shouldRestart) {
			void this.connect(resourceKinds);
		}
	}

	/** Test/operator helper: intentionally allow a previously seen task to re-notify. */
	resetDeduplication() {
		this.deliveredOccurrences.clear();
		this.latestEventTimes.clear();
	}
}

export const taskStream = new TaskStreamStore();
registerSessionResetListener((options) => taskStream.resetSession(options));

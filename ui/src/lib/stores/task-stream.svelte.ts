import { browser } from '$app/env';
import { clearToken, isLoggedIn } from '#lib/api/client.ts';
import { FRESHNESS_POLICY } from '#lib/webui/freshness.ts';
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
	event_unix_ms: number;
	error_code?: string | null;
	error_message?: string | null;
}

export type TaskStreamTransport = 'none' | 'sse' | 'polling';

export class TaskStreamStore {
	private abortCtrl: AbortController | null = null;
	private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
	// Map of task_id -> first-seen timestamp (ms). TTL-bounded so reconnects
	// do not silently drop events that re-arrive after the window expires.
	private seen = new Map<string, number>();
	private pollTimer: ReturnType<typeof setInterval> | null = null;
	private pollIntervalMs = FRESHNESS_POLICY.poll.taskFallbackMs;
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
	private readonly SEEN_TTL_MS = 60_000;

	private isCurrentSession(generation: number): boolean {
		return generation === this.sessionGeneration;
	}

	private pruneSeen(): void {
		const cutoff = Date.now() - this.SEEN_TTL_MS;
		for (const [id, ts] of this.seen) {
			if (ts < cutoff) this.seen.delete(id);
		}
	}

	private processTerminalItems(
		items: TaskUpdate[],
		source: 'SSE' | 'polling',
		generation = this.sessionGeneration
	): void {
		if (!this.isCurrentSession(generation)) return;
		this.pruneSeen();
		for (const item of items) {
			if (!this.isCurrentSession(generation)) return;
			if (!isTerminalOutcomeState(normalizeRecordedStatus(item.status))) continue;
			if (this.seen.has(item.task_id)) continue;
			this.seen.set(item.task_id, Date.now());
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
		if (this.authExpired || !isLoggedIn()) return;
		const generation = this.sessionGeneration;
		try {
			const res = await fetch('/v1/tasks', {
				method: 'POST',
				credentials: 'include',
				headers: {
					'Content-Type': 'application/json',
				},
				body: JSON.stringify({ page: 1, page_size: 50 }),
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
					item.event_unix_ms ?? item.finished_unix_ms ?? item.started_unix_ms ?? Date.now(),
				error_code: item.error_code ?? null,
				error_message: item.error_message ?? null
			}));
			this.processTerminalItems(items, 'polling', generation);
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
		const url = new URL('/v1/tasks/stream', window.location.origin);
		if (resourceKinds && resourceKinds.length > 0) {
			url.searchParams.set('resource_kinds', resourceKinds.join(','));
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
					Accept: 'text/event-stream',
				},
				signal: abortCtrl.signal,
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
			this.scheduleReconnect(resourceKinds, generation);
		} catch (err) {
			if (!isCurrentConnection()) return;
			if ((err as Error).name === 'AbortError') {
				return;
			}
			this.abortCtrl = null;
			this.status = 'error';
			this.transport = 'none';
			this.startPollingFallback();
			this.scheduleReconnect(resourceKinds, generation);
		}
	}

	async connect(resourceKinds?: string[]) {
		if (!browser) return;
		// Avoid stacking a second stream when already connected/connecting.
		if (this.status === 'connecting' || this.status === 'open') return;
		this.desiredConnection = true;
		this.lastResourceKinds = resourceKinds ? [...resourceKinds] : undefined;
		this.teardownConnection();
		if (!isLoggedIn()) {
			this.startPollingFallback();
			return;
		}
		await this.openStream(resourceKinds);
	}

	private teardownConnection() {
		// Reset reconnect backoff, but retain the TTL-bounded dedupe map so
		// SSE/poll/reconnect cannot deliver the same terminal event twice.
		this.reconnectDelay = this.initialReconnectDelay;
		this.stopPollingFallback();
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
		const resourceKinds = this.lastResourceKinds ? [...this.lastResourceKinds] : undefined;
		if (terminating) {
			this.desiredConnection = false;
			this.lastResourceKinds = undefined;
		}
		this.sessionGeneration += 1;
		this.teardownConnection();
		this.seen.clear();
		if (shouldRestart) {
			void this.connect(resourceKinds);
		}
	}

	/** Test/operator helper: intentionally allow a previously seen task to re-notify. */
	resetDeduplication() {
		this.seen.clear();
	}
}

export const taskStream = new TaskStreamStore();
registerSessionResetListener((options) => taskStream.resetSession(options));

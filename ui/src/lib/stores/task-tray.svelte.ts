/**
 * Persistent shell task tray state (#1126).
 *
 * Task rows are fetched from the authorized task list API on an interval and
 * combined with in-session operation outcomes via `buildTaskTrayView`. Active
 * and recent-failed tasks are queried separately so an older active task is
 * never hidden behind newer completed rows, and server totals keep counts and
 * truncation truthful when a query response is capped.
 *
 * Only the collapsed UI preference is persisted locally; task data is never
 * cached in browser storage, so a refresh always re-authorizes through the BFF.
 */
import { browser } from '$app/env';
import { getStoredToken } from '#lib/api/client.ts';
import { listTasks } from '#lib/bff/tasks.ts';
import type { ListTasksResponse, TaskListItem } from '#lib/bff/types.ts';
import { operationOutcomes, type OperationOutcomeEntry } from './operation-outcome.svelte.ts';
import {
	isSessionTerminatingReset,
	registerSessionResetListener,
	type SessionResetOptions
} from './session-reset.ts';
import { taskStream } from './task-stream.svelte.ts';
import {
	buildTaskTrayView,
	MAX_TRAY_TASKS,
	TASK_TRAY_FAILURE_STATUSES,
	type TaskTrayItem,
	type TaskTrayView
} from '#lib/webui/task-tray-model.ts';

export type TaskTrayUpdateState = 'idle' | 'refreshing' | 'ready' | 'error';

export const TASK_TRAY_REFRESH_MS = 15_000;
export const TASK_TRAY_COLLAPSED_KEY = 'chv-task-tray-collapsed';

function readCollapsedPreference(): boolean {
	if (!browser || typeof window === 'undefined') return true;
	try {
		const stored = window.localStorage.getItem(TASK_TRAY_COLLAPSED_KEY);
		if (stored === null) return true;
		return stored !== '0';
	} catch {
		return true;
	}
}

function writeCollapsedPreference(collapsed: boolean): void {
	if (!browser || typeof window === 'undefined') return;
	try {
		window.localStorage.setItem(TASK_TRAY_COLLAPSED_KEY, collapsed ? '1' : '0');
	} catch {
		// Private mode / storage disabled: tray still works for this session.
	}
}

function errorStatus(error: unknown): number {
	if (error && typeof error === 'object' && 'status' in error) {
		const status = (error as { status?: unknown }).status;
		return typeof status === 'number' ? status : 0;
	}
	return 0;
}

function normalizeFetchedItems(res: ListTasksResponse | null | undefined): TaskListItem[] {
	if (!res || !Array.isArray(res.items)) return [];
	return res.items.slice(0, MAX_TRAY_TASKS);
}

function serverTotal(res: ListTasksResponse | null | undefined): number {
	const total = res?.page?.total_items;
	if (typeof total === 'number' && Number.isFinite(total) && total >= 0) {
		return Math.floor(total);
	}
	return normalizeFetchedItems(res).length;
}

export class TaskTrayStore {
	tasks = $state<TaskListItem[]>([]);
	updateState = $state<TaskTrayUpdateState>('idle');
	lastUpdatedMs = $state<number | null>(null);
	collapsed = $state<boolean>(true);
	preferenceRestored = $state(false);

	private activeServerCount = $state(0);
	private failureServerCount = $state(0);
	private refreshTimer: ReturnType<typeof setInterval> | null = null;
	private pollingStarted = false;
	private inFlight: Promise<void> | null = null;
	private inFlightController: AbortController | null = null;
	private generation = 0;
	private requestSeq = 0;
	private resetInvalidatedRequestId: number | null = null;

	view = $derived.by<TaskTrayView>(() =>
		buildTaskTrayView(
			this.tasks,
			operationOutcomes.entries as OperationOutcomeEntry[],
			{
				activeCount: this.activeServerCount,
				failureCount: this.failureServerCount
			}
		)
	);

	get active(): TaskTrayItem[] {
		return this.view.active;
	}

	get recentFailures(): TaskTrayItem[] {
		return this.view.recentFailures;
	}

	get activeCount(): number {
		return this.view.activeCount;
	}

	get failureCount(): number {
		return this.view.failureCount;
	}

	get updateLabel(): string {
		const streamLabel =
			taskStream.status === 'open'
				? 'Live updates connected'
				: taskStream.status === 'error'
					? 'Updates reconnecting'
					: taskStream.status === 'connecting'
						? 'Connecting updates'
						: 'Polling updates';
		if (this.updateState === 'refreshing') return `Refreshing tasks · ${streamLabel}`;
		if (this.updateState === 'error') return `Refresh unavailable · ${streamLabel}`;
		const clock = this.lastUpdatedMs
			? `Updated ${new Date(this.lastUpdatedMs).toLocaleTimeString('en-US', {
					hour: '2-digit',
					minute: '2-digit',
					second: '2-digit'
				})}`
			: 'Not refreshed yet';
		return `${clock} · ${streamLabel}`;
	}

	restorePreference(): void {
		if (this.preferenceRestored) return;
		this.collapsed = readCollapsedPreference();
		this.preferenceRestored = true;
	}

	setCollapsed(collapsed: boolean): void {
		this.collapsed = collapsed;
		writeCollapsedPreference(collapsed);
	}

	toggle(): void {
		this.setCollapsed(!this.collapsed);
	}

	start(): void {
		if (!browser) return;
		this.restorePreference();
		this.pollingStarted = true;
		void this.refresh();
		if (!this.refreshTimer) {
			this.refreshTimer = setInterval(() => {
				void this.refresh();
			}, TASK_TRAY_REFRESH_MS);
		}
	}

	stop(): void {
		this.pollingStarted = false;
		if (this.refreshTimer) {
			clearInterval(this.refreshTimer);
			this.refreshTimer = null;
		}
	}

	private ensurePollingTimer(): void {
		if (!this.pollingStarted || this.refreshTimer) return;
		this.refreshTimer = setInterval(() => {
			void this.refresh();
		}, TASK_TRAY_REFRESH_MS);
	}

	refresh(): Promise<void> {
		if (!browser) return Promise.resolve();
		if (taskStream.authExpired) return Promise.resolve();
		if (this.inFlight) return this.inFlight;

		const generation = this.generation;
		const requestId = ++this.requestSeq;
		this.resetInvalidatedRequestId = null;
		const token = getStoredToken() ?? undefined;
		const isCurrent = () =>
			this.generation === generation &&
			this.requestSeq === requestId &&
			(getStoredToken() ?? undefined) === token;

		this.updateState = 'refreshing';
		const controller = new AbortController();
		this.inFlightController = controller;

		const activeRequest = listTasks(
			{ page: 1, page_size: MAX_TRAY_TASKS, filters: { window: 'active' } },
			token,
			controller.signal
		);
		const failureRequests = TASK_TRAY_FAILURE_STATUSES.map((status) =>
			listTasks(
				{ page: 1, page_size: MAX_TRAY_TASKS, filters: { status } },
				token,
				controller.signal
			)
		);

		const promise = Promise.all([activeRequest, Promise.all(failureRequests)])
			.then(([activeRes, failureResponses]) => {
				// A reset/logout/account change invalidates this request; a late
				// response must never repopulate cleared tray state.
				if (!isCurrent()) return;
				const failureRows = failureResponses.flatMap((res) => normalizeFetchedItems(res));
				// Status queries are disjoint, so summing server totals keeps the
				// aggregate count truthful even when each bounded query is capped.
				// Bound the merged rows to the newest MAX_TRAY_TASKS across statuses.
				const failureById = new Map<string, TaskListItem>();
				for (const row of failureRows) {
					if (row && typeof row.task_id === 'string' && row.task_id) {
						failureById.set(row.task_id, row);
					}
				}
				const boundedFailures = Array.from(failureById.values())
					.sort((a, b) => {
						const aTime = a.finished_unix_ms ?? a.started_unix_ms ?? 0;
						const bTime = b.finished_unix_ms ?? b.started_unix_ms ?? 0;
						return bTime - aTime;
					})
					.slice(0, MAX_TRAY_TASKS);
				this.tasks = [...normalizeFetchedItems(activeRes), ...boundedFailures];
				this.activeServerCount = serverTotal(activeRes);
				this.failureServerCount = failureResponses.reduce(
					(sum, res) => sum + serverTotal(res),
					0
				);
				this.lastUpdatedMs = Date.now();
				this.updateState = 'ready';
			})
			.catch((error) => {
				const status = errorStatus(error);
				if (!isCurrent()) {
					// A real BFF/API 401/403 calls notifySessionReset() synchronously
					// before rejecting, which resets this store and invalidates the
					// in-flight request. Preserve the intended error state for that
					// request when no newer refresh has superseded it so polling
					// can recover on the next interval.
					if (
						(status === 401 || status === 403) &&
						this.resetInvalidatedRequestId === requestId &&
						this.inFlight === null
					) {
						this.resetInvalidatedRequestId = null;
						this.updateState = 'error';
					}
					return;
				}
				this.resetInvalidatedRequestId = null;
				// Never retain task rows or operation outcomes after an
				// authorization failure.
				if (status === 401 || status === 403) {
					this.reset({ reason: 'auth', sessionTerminated: status === 401 });
					operationOutcomes.clear();
					this.updateState = 'error';
					return;
				}
				this.updateState = 'error';
			})
			.finally(() => {
				if (this.generation === generation && this.requestSeq === requestId) {
					this.inFlight = null;
					this.inFlightController = null;
				}
			});

		this.inFlight = promise;
		return promise;
	}

	/** Test/lifecycle helper: clear in-memory rows without touching storage. */
	reset(options?: Pick<SessionResetOptions, 'reason' | 'sessionTerminated'>): void {
		// Invalidate any in-flight request and abort its network work before
		// clearing state so a late resolution or rejection is ignored. Only an
		// auth-triggered reset may preserve an error state for the request that
		// caused it; an explicit logout/session clear must stay idle even if an
		// old request later rejects with an auth error.
		if (options?.reason === 'auth' && this.inFlight !== null) {
			this.resetInvalidatedRequestId = this.requestSeq;
		}
		this.generation += 1;
		this.requestSeq += 1;
		if (this.inFlightController) {
			try {
				this.inFlightController.abort();
			} catch {
				// Already aborted or unavailable in this runtime.
			}
			this.inFlightController = null;
		}
		this.inFlight = null;
		if (isSessionTerminatingReset(options)) {
			// Logout/401/PASSWORD_CHANGE_REQUIRED ends task polling until the
			// shell is mounted again after re-authentication.
			this.pollingStarted = false;
			this.stop();
		} else {
			// An ordinary per-action 403 clears account-scoped rows but keeps
			// mounted background polling alive for recovery on the next interval.
			this.ensurePollingTimer();
		}
		this.tasks = [];
		this.activeServerCount = 0;
		this.failureServerCount = 0;
		this.updateState = 'idle';
		this.lastUpdatedMs = null;
	}
}

export const taskTray = new TaskTrayStore();
registerSessionResetListener((options) => taskTray.reset(options));
